//! The docker-exec relay copies both directions and exits even if stdin remains open.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn relay_copies_lines_and_exits_on_socket_eof() {
    #[cfg(target_os = "linux")]
    if !std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| wrapt_threadd::cli::user_from_status(&s).is_some())
    {
        return;
    }
    let dir = tempfile::Builder::new()
        .prefix("rc")
        .tempdir_in("/tmp")
        .unwrap();
    let listener = UnixListener::bind(dir.path().join("control.sock")).unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket.write_all(b"{\"t\":\"hello\"}\n").unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "{\"t\":\"ping\"}\n");
        socket.write_all(b"{\"t\":\"pong\"}\n").unwrap();
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .arg("relay")
        .arg("--run-dir")
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"{\"t\":\"ping\"}\n").unwrap();
    let began = Instant::now();
    while child.try_wait().unwrap().is_none() && began.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let exited = child.try_wait().unwrap().is_some();
    if !exited {
        child.kill().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    server.join().unwrap();
    assert!(exited, "relay stayed open after socket EOF");
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"{\"t\":\"hello\"}\n{\"t\":\"pong\"}\n");
}
