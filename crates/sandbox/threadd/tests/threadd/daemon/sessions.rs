use super::common::*;
use std::io::Write;
use wrapt_threadd::{Settings, tmux::Tmux};
use wrapt_tunnel_api::proto::{self, control_msg};

#[tokio::test]
async fn bootstrap_creates_only_the_agent_window_with_options_and_keeps_existing_session() {
    if !tmux_available() {
        return;
    }
    let socket = Socket::new();
    let tmux = Tmux::new(
        &Settings {
            tmux_socket: socket.path.clone(),
            workdir: socket.dir.path().to_owned(),
            ..Settings::default()
        },
        "TH-27",
    )
    .unwrap();
    tmux.bootstrap().await.unwrap();
    // OS5c-3: shells open as console tabs, the setup window with its run.
    assert_eq!(
        socket.command(&["list-windows", "-t", "th-27", "-F", "#{window_name}"]),
        "agent"
    );
    for (name, value) in [
        ("history-limit", "50000"),
        ("window-size", "latest"),
        ("aggressive-resize", "on"),
        ("status", "off"),
    ] {
        assert_eq!(
            socket.command(&["show-options", "-A", "-v", "-t", "th-27", name]),
            value
        );
    }
    assert_eq!(
        socket.command(&[
            "display-message",
            "-p",
            "-t",
            "th-27:agent",
            "#{history_limit}"
        ]),
        "50000"
    );
    let target = "th-27:agent";
    assert_eq!(
        socket.command(&["show-options", "-A", "-v", "-t", target, "window-size"]),
        "latest"
    );
    assert_eq!(
        socket.command(&[
            "show-options",
            "-A",
            "-v",
            "-t",
            target,
            "aggressive-resize"
        ]),
        "on"
    );
    assert_eq!(
        socket.command(&[
            "display-message",
            "-p",
            "-t",
            target,
            "#{pane_current_path}"
        ]),
        socket.dir.path().canonicalize().unwrap().to_str().unwrap()
    );
    socket.command(&["set-option", "-t", "th-27", "@marker", "survives"]);
    socket.command(&["new-window", "-d", "-t", "th-27", "-n", "marker"]);
    tmux.bootstrap().await.unwrap();
    assert_eq!(
        socket.command(&["show-options", "-v", "-t", "th-27", "@marker"]),
        "survives"
    );
    assert!(
        socket
            .command(&["list-windows", "-t", "th-27", "-F", "#{window_name}"])
            .contains("marker")
    );
}

#[tokio::test]
async fn pty_echo_close_and_group_cleanup_leave_base_alive() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    stack.add_window("shell");
    let mut control = stack.ready().await;
    let mut data = open_pty(&mut stack, &control, 1, "shell", false).await;
    let suffix = uuid::Uuid::new_v4().to_string();
    let marker = format!("hello-{suffix}");
    // Keep the complete expected string out of the input, so terminal echo cannot pass.
    data.send(format!("echo hello-\"{suffix}\"\r").as_bytes())
        .await;
    data.until(&marker).await;
    control
        .send(control_msg::Msg::CloseStream(proto::CloseStream {
            stream_id: 1,
        }))
        .await;
    control
        .next(|m| matches!(m, control_msg::Msg::StreamExit(e) if e.stream_id == 1 && e.code != 0))
        .await;
    poll("viewer removed", || {
        !stack
            .socket
            .command(&["list-sessions", "-F", "#{session_name}"])
            .contains("_v1")
    })
    .await;
    assert!(
        stack
            .socket
            .command(&["list-sessions", "-F", "#{session_name}"])
            .contains("th-27")
    );
    stack.shutdown().await;
}

#[tokio::test]
async fn pty_client_exit_reports_code_and_shutdown_preserves_tmux() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    stack.add_window("shell");
    let mut control = stack.ready().await;
    let mut data = open_pty(&mut stack, &control, 19, "shell", false).await;
    data.send(b"printf 'attached-%s\\n' ready\r").await;
    data.until("attached-ready").await;
    let clients = stack
        .socket
        .command(&["list-clients", "-F", "#{client_name}\t#{session_name}"]);
    let client = clients
        .lines()
        .find_map(|line| line.strip_suffix("\tth-27_v19"))
        .unwrap();
    stack.socket.command(&["detach-client", "-t", client]);
    assert_eq!(data.end().await, 0);
    control
        .next(|m| matches!(m, control_msg::Msg::StreamExit(e) if e.stream_id == 19 && e.code == 0))
        .await;
    tokio::time::timeout(LIMIT, stack.stop_daemon())
        .await
        .unwrap();
    assert_eq!(
        stack
            .socket
            .command(&["list-sessions", "-F", "#{session_name}"]),
        "th-27"
    );
    assert_eq!(
        stack
            .socket
            .command(&["list-windows", "-t", "th-27", "-F", "#{window_name}"]),
        "agent\nshell"
    );
}

/// tmux 3.4 (Ubuntu 24.04) segfaults when the server destroys a `destroy-unattached` session while
/// the client that was attached to it is still detaching: the attach client then reports "lost
/// server" and exits 1, and every session in that server is gone. One detach crashed about one run
/// in ten, so this repeats it until a crash is all but certain; it passes on a tmux without the bug.
#[tokio::test]
async fn repeated_viewer_detaches_do_not_crash_the_tmux_server() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    stack.add_window("shell");
    let mut control = stack.ready().await;
    for id in 100..140_u64 {
        let mut data = open_pty(&mut stack, &control, id, "shell", false).await;
        data.send(format!("printf 'attached-%s\\n' {id}\r").as_bytes())
            .await;
        data.until(&format!("attached-{id}")).await;
        let clients =
            stack
                .socket
                .command(&["list-clients", "-F", "#{client_name}\t#{session_name}"]);
        let suffix = format!("\tth-27_v{id}");
        let client = clients
            .lines()
            .find_map(|line| line.strip_suffix(suffix.as_str()))
            .unwrap();
        stack.socket.command(&["detach-client", "-t", client]);
        assert_eq!(data.end().await, 0, "viewer {id} lost the tmux server");
        control
            .next(|m| matches!(m, control_msg::Msg::StreamExit(e) if e.stream_id == id && e.code == 0))
            .await;
    }
    assert_eq!(
        stack
            .socket
            .command(&["list-sessions", "-F", "#{session_name}"]),
        "th-27"
    );
    stack.shutdown().await;
}

/// Viewer sessions no longer destroy themselves when unattached, so a threadd killed with viewers
/// open leaves them in the tmux server; the next start removes exactly those and nothing else.
#[tokio::test]
async fn start_removes_viewer_sessions_left_by_a_killed_threadd() {
    if !tmux_available() {
        return;
    }
    let stack = Stack::start_with(22, |dir, settings| {
        let created = |args: &[&str]| {
            let status = std::process::Command::new("tmux")
                .args(["-f", "/dev/null", "-S"])
                .arg(&settings.tmux_socket)
                .args(args)
                .current_dir(dir)
                .status()
                .unwrap();
            assert!(status.success(), "tmux {args:?}");
        };
        // Left by the previous process: th-27's viewers. The others are not its viewers.
        created(&["new-session", "-d", "-s", "th-27_v9"]);
        created(&["new-session", "-d", "-s", "th-27_v10"]);
        created(&["new-session", "-d", "-s", "th-27_vx"]);
        created(&["new-session", "-d", "-s", "th-270_v1"]);
        created(&["new-session", "-d", "-s", "other"]);
    })
    .await;
    let mut sessions: Vec<String> = stack
        .socket
        .command(&["list-sessions", "-F", "#{session_name}"])
        .lines()
        .map(str::to_owned)
        .collect();
    sessions.sort();
    assert_eq!(sessions, ["other", "th-27", "th-270_v1", "th-27_vx"]);
    stack.shutdown().await;
}

#[tokio::test]
async fn readonly_drops_input_in_threadd_and_tmux_enforces_it_independently() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    stack.add_window("shell");
    let control = stack.ready().await;
    let readonly = open_pty(&mut stack, &control, 2, "shell", true).await;
    let rejected = stack.socket.dir.path().join("rejected-by-threadd");
    readonly
        .send(format!("touch {}\r", rejected.display()).as_bytes())
        .await;
    poll("read-only bytes counted", || {
        stack.running().state.dropped_readonly_bytes() > 0
    })
    .await;
    assert!(!rejected.exists());

    // Deliberately bypass threadd: write directly into a portable-pty attached with -r.
    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize::default())
        .unwrap();
    let mut cmd = portable_pty::CommandBuilder::new("tmux");
    cmd.args([
        "-S",
        stack.socket.path.to_str().unwrap(),
        "attach",
        "-t",
        "th-27",
        "-r",
        "-f",
        "ignore-size",
    ]);
    cmd.env("TERM", "xterm-256color");
    let mut child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    struct ChildGuard(Box<dyn portable_pty::Child + Send + Sync>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let pid = child.process_id().unwrap();
    // Use a guard before assertions so failures cannot leave this client behind.
    let _ = child.try_wait();
    let _child = ChildGuard(child);
    poll("direct read-only attach", || {
        stack
            .socket
            .command(&["list-clients", "-F", "#{client_pid} #{client_flags}"])
            .lines()
            .any(|s| s.starts_with(&format!("{pid} ")) && s.contains("read-only"))
    })
    .await;
    let rejected = stack.socket.dir.path().join("rejected-by-tmux");
    let mut writer = pair.master.take_writer().unwrap();
    writer
        .write_all(format!("touch {}\r", rejected.display()).as_bytes())
        .unwrap();
    // A writable peer's ordered barrier proves the pane processed input after the attempt.
    let mut writer_stream = open_pty(&mut stack, &control, 3, "shell", false).await;
    writer_stream.send(b"echo readonly-\"barrier\"\r").await;
    writer_stream.until("readonly-barrier").await;
    assert!(!rejected.exists());
    drop(writer);
    drop(pair.master);
    drop(_child);
    stack.shutdown().await;
}

#[tokio::test]
async fn each_viewer_selects_its_own_window_and_only_writers_resize() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    stack.add_window("shell");
    let control = stack.ready().await;
    let mut a = open_pty(&mut stack, &control, 4, "agent", false).await;
    let b = open_pty(&mut stack, &control, 5, "agent", true).await;
    control
        .send(control_msg::Msg::SelectWindow(proto::SelectWindow {
            stream_id: 4,
            name: "shell".into(),
        }))
        .await;
    poll("viewer A on shell", || {
        stack
            .socket
            .command(&["display-message", "-p", "-t", "th-27_v4", "#{window_name}"])
            == "shell"
    })
    .await;
    assert_eq!(
        stack
            .socket
            .command(&["display-message", "-p", "-t", "th-27_v5", "#{window_name}"]),
        "agent"
    );
    control
        .send(control_msg::Msg::SelectWindow(proto::SelectWindow {
            stream_id: 5,
            name: "shell".into(),
        }))
        .await;
    poll("viewer B on shell", || {
        stack
            .socket
            .command(&["display-message", "-p", "-t", "th-27_v5", "#{window_name}"])
            == "shell"
    })
    .await;
    control
        .send(control_msg::Msg::Resize(proto::Resize {
            stream_id: 4,
            cols: 132,
            rows: 41,
        }))
        .await;
    poll("interactive resize", || {
        stack.socket.command(&[
            "display-message",
            "-p",
            "-t",
            "th-27:shell",
            "#{window_width}x#{window_height}",
        ]) == "132x41"
    })
    .await;
    control
        .send(control_msg::Msg::Resize(proto::Resize {
            stream_id: 5,
            cols: 62,
            rows: 19,
        }))
        .await;
    poll("read-only PTY resized", || {
        stack
            .socket
            .command(&[
                "list-clients",
                "-F",
                "#{session_name} #{client_width}x#{client_height}",
            ])
            .contains("th-27_v5 62x19")
    })
    .await;
    assert_eq!(
        stack.socket.command(&[
            "display-message",
            "-p",
            "-t",
            "th-27:shell",
            "#{window_width}x#{window_height}"
        ]),
        "132x41"
    );
    a.send(b"echo resize-\"barrier\"\r").await;
    a.until("resize-barrier").await;
    drop(b);
    stack.shutdown().await;
}

#[tokio::test]
async fn control_reports_windows_panes_driver_and_restarts_after_exit() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    control.status(&["agent"]).await;
    let mut pane_changes = stack.running().state.subscribe_pane_changes();
    stack
        .socket
        .command(&["new-window", "-d", "-t", "th-27", "-n", "extra"]);
    control.status(&["agent", "extra"]).await;
    poll("pane snapshot", || {
        stack
            .running()
            .state
            .panes()
            .iter()
            .any(|p| p.window == "extra")
    })
    .await;
    tokio::time::timeout(LIMIT, pane_changes.recv())
        .await
        .unwrap()
        .unwrap();
    stack
        .socket
        .command(&["rename-window", "-t", "th-27:extra", "renamed"]);
    control.status(&["agent", "renamed"]).await;
    stack
        .socket
        .command(&["kill-window", "-t", "th-27:renamed"]);
    control.status(&["agent"]).await;
    stack.running().state.set_driver("console");
    control
        .next(|m| matches!(m, control_msg::Msg::Status(s) if s.driver == "console"))
        .await;
    let generation = stack.running().state.control_generation();
    let clients = stack.socket.command(&[
        "list-clients",
        "-F",
        "#{client_name} #{client_control_mode}",
    ]);
    let client = clients
        .lines()
        .find_map(|line| line.strip_suffix(" 1"))
        .expect("control client");
    stack.socket.command(&["detach-client", "-t", client]);
    poll("control client restart", || {
        stack.running().state.control_generation() > generation
    })
    .await;
    stack
        .socket
        .command(&["new-window", "-d", "-t", "th-27", "-n", "after-restart"]);
    control.status(&["agent", "after-restart"]).await;
    stack.shutdown().await;
}

#[tokio::test]
async fn a_stalled_pty_never_blocks_another_stream() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    stack.add_window("shell");
    let mut control = stack.ready().await;
    let stalled = open_pty(&mut stack, &control, 6, "shell", false).await;
    // Generate changing terminal output, beyond both HTTP/2 and application stream windows.
    stalled
        .send(b"while :; do head -c 8192 /dev/urandom | od -An -tx1; done\r")
        .await;
    poll("stalled stream has output", || !stalled.rx.is_empty()).await;
    let mut other = open_pty(&mut stack, &control, 7, "agent", false).await;
    let suffix = uuid::Uuid::new_v4().to_string();
    let marker = format!("independent-{suffix}");
    other
        .send(format!("echo independent-\"{suffix}\"\r").as_bytes())
        .await;
    other.until(&marker).await;
    control
        .send(control_msg::Msg::CloseStream(proto::CloseStream {
            stream_id: 6,
        }))
        .await;
    control
        .next(|m| matches!(m, control_msg::Msg::StreamExit(e) if e.stream_id == 6 && e.code != 0))
        .await;
    stack
        .socket
        .command(&["send-keys", "-t", "th-27:shell", "C-c"]);
    drop(stalled);
    stack.shutdown().await;
}

/// The window a viewer's grouped session shows.
fn shows(stack: &Stack, id: u64) -> String {
    stack.socket.command(&[
        "display-message",
        "-p",
        "-t",
        &format!("th-27_v{id}"),
        "#{window_name}",
    ])
}

fn window_names(stack: &Stack) -> String {
    stack
        .socket
        .command(&["list-windows", "-t", "th-27", "-F", "#{window_name}"])
}

async fn selected(control: &mut Control) -> (u64, String) {
    match control
        .next(|m| matches!(m, control_msg::Msg::Selected(_)))
        .await
    {
        control_msg::Msg::Selected(s) => (s.stream_id, s.window),
        _ => unreachable!(),
    }
}

async fn open_window(control: &Control, stream_id: u64) {
    control
        .send(control_msg::Msg::OpenWindow(proto::OpenWindow {
            stream_id,
        }))
        .await;
}

async fn close_window(control: &Control, stream_id: u64, name: &str) {
    control
        .send(control_msg::Msg::CloseWindow(proto::CloseWindow {
            stream_id,
            name: name.into(),
        }))
        .await;
}

/// OS5c-3 D3: "+" opens `shell`, then `shell-2`, ... in the workspace, shown only to the viewer
/// that asked and told to it alone; a read-only viewer opens nothing; at eight shells no window
/// opens and the viewer is told the window it keeps. The status says this threadd has tabs.
#[tokio::test]
async fn open_window_names_shells_moves_only_the_asking_viewer_and_stops_at_eight() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    control
        .next(|m| matches!(m, control_msg::Msg::Status(s) if s.windows == ["agent"] && s.tabs && s.setup.is_empty()))
        .await;
    let _a = open_pty(&mut stack, &control, 4, "agent", false).await;
    let _b = open_pty(&mut stack, &control, 5, "agent", false).await;
    let _r = open_pty(&mut stack, &control, 6, "agent", true).await;
    open_window(&control, 4).await;
    assert_eq!(selected(&mut control).await, (4, "shell".into()));
    poll("viewer A on its new shell", || shows(&stack, 4) == "shell").await;
    assert_eq!(shows(&stack, 5), "agent");
    assert_eq!(shows(&stack, 6), "agent");
    assert_eq!(
        stack.socket.command(&[
            "display-message",
            "-p",
            "-t",
            "th-27:shell",
            "#{pane_current_path}"
        ]),
        stack
            .socket
            .dir
            .path()
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    poll("status with the new tab", || {
        stack.running().state.status().windows == ["agent", "shell"]
    })
    .await;
    open_window(&control, 4).await;
    assert_eq!(selected(&mut control).await, (4, "shell-2".into()));
    open_window(&control, 6).await;
    open_window(&control, 5).await;
    assert_eq!(
        selected(&mut control).await,
        (5, "shell-3".into()),
        "a read-only viewer opens no tab"
    );
    poll("viewer B on shell-3", || shows(&stack, 5) == "shell-3").await;
    assert_eq!(shows(&stack, 6), "agent");
    for n in 4..=8 {
        open_window(&control, 5).await;
        assert_eq!(selected(&mut control).await, (5, format!("shell-{n}")));
    }
    open_window(&control, 5).await;
    assert_eq!(
        selected(&mut control).await,
        (5, "shell-8".into()),
        "at eight shells the viewer keeps its window"
    );
    assert_eq!(
        window_names(&stack)
            .lines()
            .filter(|w| w.starts_with("shell"))
            .count(),
        8
    );
    stack.shutdown().await;
}

/// Two owner connections that open a tab at the same moment each get their own window, each told
/// by its own `Selected`.
#[tokio::test]
async fn two_viewers_opening_at_once_get_two_names_each_told_by_its_own_selected() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    let _a = open_pty(&mut stack, &control, 4, "agent", false).await;
    let _b = open_pty(&mut stack, &control, 5, "agent", false).await;
    open_window(&control, 4).await;
    open_window(&control, 5).await;
    let mut got = vec![selected(&mut control).await, selected(&mut control).await];
    got.sort();
    assert_eq!(got[0].0, 4);
    assert_eq!(got[1].0, 5);
    assert_ne!(got[0].1, got[1].1);
    let mut names = vec![got[0].1.clone(), got[1].1.clone()];
    names.sort();
    assert_eq!(names, ["shell", "shell-2"]);
    for (id, window) in &got {
        poll("each viewer on its own shell", || {
            shows(&stack, *id) == *window
        })
        .await;
    }
    stack.shutdown().await;
}

/// × closes a shell, never `agent`, an unknown window or anything a read-only viewer asks; every
/// viewer that showed the closed window goes to `agent` and is told so.
#[tokio::test]
async fn close_window_refuses_agent_unknown_and_read_only_and_moves_viewers_to_agent() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    let _a = open_pty(&mut stack, &control, 4, "agent", false).await;
    let _r = open_pty(&mut stack, &control, 6, "agent", true).await;
    open_window(&control, 4).await;
    assert_eq!(selected(&mut control).await, (4, "shell".into()));
    control
        .send(control_msg::Msg::SelectWindow(proto::SelectWindow {
            stream_id: 6,
            name: "shell".into(),
        }))
        .await;
    assert_eq!(selected(&mut control).await, (6, "shell".into()));
    close_window(&control, 6, "shell").await;
    close_window(&control, 4, "agent").await;
    close_window(&control, 4, "nothing-here").await;
    open_window(&control, 4).await;
    assert_eq!(selected(&mut control).await, (4, "shell-2".into()));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(window_names(&stack), "agent\nshell\nshell-2");
    close_window(&control, 4, "shell").await;
    assert_eq!(
        selected(&mut control).await,
        (6, "agent".into()),
        "the viewer of the closed tab goes to agent"
    );
    poll("read-only viewer on agent", || shows(&stack, 6) == "agent").await;
    assert_eq!(shows(&stack, 4), "shell-2");
    close_window(&control, 4, "shell-2").await;
    assert_eq!(selected(&mut control).await, (4, "agent".into()));
    poll("status without the tabs", || {
        stack.running().state.status().windows == ["agent"]
    })
    .await;
    stack.shutdown().await;
}

/// A viewer's own select is answered with `Selected`; a window that is gone (closed meanwhile,
/// or the window of a reconnect's ticket) leaves the viewer on `agent` and keeps its stream.
#[tokio::test]
async fn select_answers_with_selected_and_a_gone_window_falls_back_to_agent() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    let mut a = open_pty(&mut stack, &control, 4, "agent", false).await;
    stack.add_window("shell");
    control
        .send(control_msg::Msg::SelectWindow(proto::SelectWindow {
            stream_id: 4,
            name: "shell".into(),
        }))
        .await;
    assert_eq!(selected(&mut control).await, (4, "shell".into()));
    control
        .send(control_msg::Msg::SelectWindow(proto::SelectWindow {
            stream_id: 4,
            name: "gone".into(),
        }))
        .await;
    assert_eq!(selected(&mut control).await, (4, "agent".into()));
    a.send(b"echo still-\"alive\"\r").await;
    a.until("still-alive").await;
    let _b = open_pty(&mut stack, &control, 5, "shell-7", false).await;
    assert_eq!(selected(&mut control).await, (5, "agent".into()));
    assert_eq!(shows(&stack, 5), "agent");
    stack.shutdown().await;
}

/// The setup window comes with a setup run, goes after a run that succeeds and stays, as the
/// "Setup failed" tab, after one that fails; it is not closed while its run is in progress, and
/// the status says `running`, `failed` or nothing (OS5c-3 D3).
#[tokio::test]
async fn setup_window_appears_with_a_run_goes_after_success_and_stays_after_failure() {
    use wrapt_threadd::steps::{SetupRun, SetupRunner, TmuxSetupRunner};
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    // Opened before the setup window exists: its recording streams come later.
    let _owner = open_pty(&mut stack, &control, 9, "agent", false).await;
    let running = stack.running();
    let state = running.state.clone();
    let tmux = running.tmux.clone();
    let (_console, handles) = tokio::sync::watch::channel(Some(wrapt_threadd::ConsoleHandles {
        tmux: tmux.clone(),
        state: state.clone(),
        tunnel: running.tunnel.clone(),
        recorder: running.recorder.clone(),
    }));
    let runner = std::sync::Arc::new(TmuxSetupRunner::new(handles));
    let dir = stack.socket.dir.path().to_owned();
    let status = dir.join("setup.status");
    let gate = dir.join("setup-gate");
    let run = |id: &str, code: i32| {
        let script = dir.join(format!("{id}.sh"));
        std::fs::write(
            &script,
            format!(
                "while [ ! -f {} ]; do sleep 0.05; done\nprintf '%s %s\\n' {id} {code} >> {}\nexit {code}\n",
                gate.display(),
                status.display()
            ),
        )
        .unwrap();
        SetupRun::new(script, status.clone(), id, Settings::default())
    };
    std::fs::write(&status, "").unwrap();
    let success = run("run-1", 0);
    let task = {
        let runner = runner.clone();
        tokio::spawn(async move { runner.run(success).await })
    };
    control
        .next(|m| matches!(m, control_msg::Msg::Status(s) if s.setup == "running" && s.windows == ["agent", "setup"]))
        .await;
    assert!(
        !tmux.close_window("setup", &state).await.unwrap(),
        "a running setup is not closed"
    );
    std::fs::write(&gate, "").unwrap();
    assert_eq!(task.await.unwrap().unwrap(), 0);
    control
        .next(|m| matches!(m, control_msg::Msg::Status(s) if s.setup.is_empty() && s.windows == ["agent"]))
        .await;
    std::fs::remove_file(&gate).unwrap();
    let failure = run("run-2", 3);
    let task = {
        let runner = runner.clone();
        tokio::spawn(async move { runner.run(failure).await })
    };
    control
        .next(|m| matches!(m, control_msg::Msg::Status(s) if s.setup == "running"))
        .await;
    std::fs::write(&gate, "").unwrap();
    assert_eq!(task.await.unwrap().unwrap(), 3);
    control
        .next(|m| matches!(m, control_msg::Msg::Status(s) if s.setup == "failed" && s.windows == ["agent", "setup"]))
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        window_names(&stack),
        "agent\nsetup",
        "a failed run's window stays"
    );
    control
        .send(control_msg::Msg::SelectWindow(proto::SelectWindow {
            stream_id: 9,
            name: "setup".into(),
        }))
        .await;
    assert_eq!(selected(&mut control).await, (9, "setup".into()));
    close_window(&control, 9, "setup").await;
    assert_eq!(selected(&mut control).await, (9, "agent".into()));
    poll("no setup tab once it is closed", || {
        let status = stack.running().state.status();
        status.setup.is_empty() && status.windows == ["agent"]
    })
    .await;
    stack.shutdown().await;
}

/// A window that goes away by itself (setup removed after its run
/// succeeded) moves its viewers to `agent` and tells them, as an explicit close does; tmux alone
/// would show them another window (here the shell) while the browser shows `agent`.
#[tokio::test]
async fn viewers_of_a_setup_window_removed_after_success_go_to_agent_not_to_a_shell() {
    use wrapt_threadd::steps::{SetupRun, SetupRunner, TmuxSetupRunner};
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    let _owner = open_pty(&mut stack, &control, 9, "agent", false).await;
    open_window(&control, 9).await;
    assert_eq!(selected(&mut control).await, (9, "shell".into()));
    let running = stack.running();
    let state = running.state.clone();
    let (_console, handles) = tokio::sync::watch::channel(Some(wrapt_threadd::ConsoleHandles {
        tmux: running.tmux.clone(),
        state: state.clone(),
        tunnel: running.tunnel.clone(),
        recorder: running.recorder.clone(),
    }));
    let runner = TmuxSetupRunner::new(handles);
    let dir = stack.socket.dir.path().to_owned();
    let status = dir.join("setup.status");
    let gate = dir.join("setup-gate");
    let script = dir.join("run-1.sh");
    std::fs::write(
        &script,
        format!(
            "while [ ! -f {} ]; do sleep 0.05; done\nprintf '%s %s\\n' run-1 0 >> {}\nexit 0\n",
            gate.display(),
            status.display()
        ),
    )
    .unwrap();
    std::fs::write(&status, "").unwrap();
    let run = SetupRun::new(script, status.clone(), "run-1", Settings::default());
    let task = tokio::spawn(async move { runner.run(run).await });
    poll("the setup window is open", || {
        state.status().windows == ["agent", "shell", "setup"]
    })
    .await;
    control
        .send(control_msg::Msg::SelectWindow(proto::SelectWindow {
            stream_id: 9,
            name: "setup".into(),
        }))
        .await;
    assert_eq!(selected(&mut control).await, (9, "setup".into()));
    std::fs::write(&gate, "").unwrap();
    assert_eq!(task.await.unwrap().unwrap(), 0);
    assert_eq!(
        selected(&mut control).await,
        (9, "agent".into()),
        "the viewer of the removed setup window is told it shows agent"
    );
    poll("the viewer shows agent", || shows(&stack, 9) == "agent").await;
    stack.shutdown().await;
}

/// A shell whose shell exits closes its window; its viewers go to `agent` and are told so.
#[tokio::test]
async fn viewers_of_a_shell_that_exits_go_to_agent() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    let _watcher = open_pty(&mut stack, &control, 8, "agent", true).await;
    let owner = open_pty(&mut stack, &control, 9, "agent", false).await;
    open_window(&control, 9).await;
    assert_eq!(selected(&mut control).await, (9, "shell".into()));
    open_window(&control, 9).await;
    assert_eq!(selected(&mut control).await, (9, "shell-2".into()));
    control
        .send(control_msg::Msg::SelectWindow(proto::SelectWindow {
            stream_id: 8,
            name: "shell-2".into(),
        }))
        .await;
    assert_eq!(selected(&mut control).await, (8, "shell-2".into()));
    poll("the owner shows shell-2", || shows(&stack, 9) == "shell-2").await;
    owner.send(b"exit\r").await;
    let mut got = vec![selected(&mut control).await, selected(&mut control).await];
    got.sort();
    assert_eq!(got, [(8, "agent".into()), (9, "agent".into())]);
    poll("both viewers show agent", || {
        shows(&stack, 8) == "agent" && shows(&stack, 9) == "agent"
    })
    .await;
    assert_eq!(window_names(&stack), "agent\nshell");
    stack.shutdown().await;
}
