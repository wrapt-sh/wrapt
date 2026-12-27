//! A controller that the server started stops by itself once that server is gone (2026-12-10,
//! plan `2026-12-10-local-runner-restart-lease` D3): `control --parent-pid <pid>` watches its
//! parent, and when the server dies without a stop path (SIGKILL, a crash) the orphan stops as
//! on SIGTERM. Runs the real binary against the fake core.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;

use serde_json::json;
use std::time::{Duration, Instant};
use wrapt_threads_api::internal::RunnerProfileView;

const PROFILE: &str = "managed-local";

fn host_view(root: &std::path::Path) -> RunnerProfileView {
    RunnerProfileView {
        name: PROFILE.into(),
        kind: "host".into(),
        config: json!({"root": root.display().to_string()}),
        secret_refs: json!({}),
        capabilities: json!({}),
        backend_identity: None,
        enabled: true,
        implicit: false,
        cross_thread: "shared".into(),
        acknowledgement_missing: false,
        epoch: None,
        version: 1,
    }
}

fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

async fn read_pid(path: &std::path::Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid in {}", path.display());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn an_orphaned_controller_stops_when_the_server_that_started_it_is_killed() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("runner");
    f.data
        .lock()
        .unwrap()
        .profiles
        .insert(PROFILE.into(), host_view(&root));
    let log = dir.path().join("controller.log");
    let pid_file = dir.path().join("controller.pid");
    // The server: it starts the controller as its child, the way the supervisor does, and waits.
    let server = dir.path().join("server.sh");
    std::fs::write(
        &server,
        "#!/bin/sh\n\"$BIN\" control --runner managed-local --core-url \"$CORE\" \
         --server-config \"$DIR/absent.toml\" --host-key \"$DIR/host_key\" --parent-pid $$ \
         > \"$LOG\" 2>&1 &\necho $! > \"$PID_FILE\"\nwait\n",
    )
    .unwrap();
    let mut parent = std::process::Command::new("/bin/sh")
        .arg(&server)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", dir.path())
        .env("WRAPT_SANDBOX_CORE_TOKEN", "fictional-core-token")
        .env("BIN", env!("CARGO_BIN_EXE_wrapt-sandbox"))
        .env("CORE", &f.url)
        .env("DIR", dir.path())
        .env("LOG", &log)
        .env("PID_FILE", &pid_file)
        .current_dir(dir.path())
        .spawn()
        .unwrap();
    let controller = read_pid(&pid_file).await;

    // The controller serves: it holds the profile's lease at the fake core.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !f.data.lock().unwrap().leases.contains_key(PROFILE) {
        if Instant::now() >= deadline || !alive(controller) {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &controller.to_string()])
                .status();
            let _ = parent.kill();
            panic!(
                "the controller never served:\n{}",
                std::fs::read_to_string(&log).unwrap_or_default()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // The server dies without a stop path: nobody signals the controller.
    parent.kill().unwrap();
    parent.wait().unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(controller) {
        if Instant::now() >= deadline {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &controller.to_string()])
                .status();
            panic!(
                "the orphaned controller kept running after its server was killed:\n{}",
                std::fs::read_to_string(&log).unwrap_or_default()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.contains("the process that started this control plane is gone"),
        "it says why it stopped:\n{text}"
    );
}
