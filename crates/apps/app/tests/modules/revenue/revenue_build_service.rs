//! The service runner against the real service of the `wrapt-dbt` image
//! (`images/dbt/service/wrapt_dbt_service.py`, ADR-0133 section 5). A stub stands in for dbt; the
//! real dbt runs in `images/dbt/tests/service-build.sh`. Needs `python3`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::io::BufRead;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use wrapt_app::ServiceRunner;
use wrapt_config::Secret;
use wrapt_revenue::{
    DbtCommand, DbtInvocation, DbtRunner, RunnerError, RunnerHandle, RunnerState,
    isolation_settings,
};

const TOKEN: &str = "test-only-token-0123456789abcdef-0123";
/// Waits while `hold` exists, then writes the two files and exits with 0.
const STUB: &str = r#"#!/bin/sh
printf '%s ' "$DBT_BUILD_SCHEMA" "$@" >> "$STUB_DIR/calls"
while [ -f "$STUB_DIR/hold" ]; do sleep 0.05; done
mkdir -p "$DBT_TARGET_PATH"
echo '{"nodes":{}}' > "$DBT_TARGET_PATH/manifest.json"
echo '{"results":[]}' > "$DBT_TARGET_PATH/run_results.json"
"#;

struct Service {
    dir: tempfile::TempDir,
    child: Child,
    port: u16,
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn(dir: &Path, port: u16) -> (Child, u16) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let path = std::env::join_paths(
        std::iter::once(dir.join("bin")).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )),
    )
    .unwrap();
    let mut child = Command::new("python3")
        .arg("-B")
        .arg(root.join("images/dbt/service/wrapt_dbt_service.py"))
        .env("PATH", path)
        .env("STUB_DIR", dir)
        .env("WRAPT_DBT_SERVICE_TOKEN", TOKEN)
        .env("WRAPT_DBT_SERVICE_LISTEN", format!("127.0.0.1:{port}"))
        .env("WRAPT_DBT_SERVICE_DIR", dir.join("runs"))
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3 runs the service");
    let mut ready = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    let port = ready
        .trim()
        .rsplit(' ')
        .next()
        .and_then(|p| p.parse().ok())
        .expect("the service names its port");
    (child, port)
}

impl Service {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let stub: PathBuf = dir.path().join("bin/dbt");
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        std::fs::write(&stub, STUB).unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (child, port) = spawn(dir.path(), 0);
        Self { dir, child, port }
    }

    fn runner(&self) -> ServiceRunner {
        ServiceRunner::new(
            &format!("http://127.0.0.1:{}", self.port),
            Secret::new(TOKEN.to_owned()),
        )
    }

    fn hold(&self) {
        std::fs::write(self.dir.path().join("hold"), "").unwrap();
    }

    fn release(&self) {
        std::fs::remove_file(self.dir.path().join("hold")).unwrap();
    }

    fn end(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    /// Ends the service and starts it again on the same port, like Compose does.
    fn restart(&mut self) {
        self.end();
        (self.child, self.port) = spawn(self.dir.path(), self.port);
    }
}

/// What the build workflow sends.
fn invocation(build_db: &str, command: DbtCommand) -> DbtInvocation {
    DbtInvocation {
        build_db: build_db.to_owned(),
        command,
        vars: BTreeMap::from([("raw_cutoff".to_owned(), "2026-07-01 09:58:00".to_owned())]),
        timezone: "Europe/London".to_owned(),
        settings: isolation_settings(),
    }
}

async fn finished(runner: &ServiceRunner, handle: &RunnerHandle) -> i32 {
    for _ in 0..200 {
        if let RunnerState::Exited { code } = runner.poll(handle).await.unwrap() {
            return code;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the run did not end");
}

fn failed(error: &RunnerError) -> &str {
    match error {
        RunnerError::Failed(why) => why,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn every_command_of_a_build_runs_and_gives_its_files() {
    let service = Service::start();
    let runner = service.runner();
    assert!(runner.configured());
    for (database, command) in [
        ("revenue_b1", DbtCommand::Run),
        (
            "revenue_b1",
            DbtCommand::Test {
                select: "tag:critical".to_owned(),
            },
        ),
        (
            "t_01a2b6d0ea59_revenue_b27",
            DbtCommand::Build {
                exclude: "tag:real_data".to_owned(),
            },
        ),
    ] {
        let handle = runner.start(invocation(database, command)).await.unwrap();
        assert_eq!(finished(&runner, &handle).await, 0);
        let files = runner.artefacts(&handle).await.unwrap();
        assert_eq!(files.manifest, b"{\"nodes\":{}}\n");
        assert_eq!(files.run_results, b"{\"results\":[]}\n");
        runner.cleanup(&handle).await.unwrap();
        runner.cleanup(&handle).await.unwrap();
        assert_eq!(runner.poll(&handle).await, Err(RunnerError::Lost));
    }
    let calls = std::fs::read_to_string(service.dir.path().join("calls")).unwrap();
    assert!(calls.starts_with("revenue_b1 run --vars"), "{calls}");
    assert!(calls.contains("revenue_b1 test --select tag:critical --vars"));
    assert!(calls.contains("t_01a2b6d0ea59_revenue_b27 build --exclude tag:real_data --vars"));
}

#[tokio::test]
async fn a_service_that_restarted_lost_the_run_and_one_that_is_down_cannot_tell() {
    let mut service = Service::start();
    let runner = service.runner();
    service.hold();
    let handle = runner
        .start(invocation("revenue_b2", DbtCommand::Run))
        .await
        .unwrap();
    assert_eq!(runner.poll(&handle).await, Ok(RunnerState::Running));
    service.end();
    failed(&runner.poll(&handle).await.unwrap_err());
    failed(&runner.stop("revenue_b2").await.unwrap_err());
    (service.child, service.port) = spawn(service.dir.path(), service.port);
    assert_eq!(runner.poll(&handle).await, Err(RunnerError::Lost));
    service.release();
    let again = runner
        .start(invocation("revenue_b2", DbtCommand::Run))
        .await
        .unwrap();
    assert_eq!(finished(&runner, &again).await, 0);
    service.restart();
    assert_eq!(runner.poll(&again).await, Err(RunnerError::Lost));
}

#[tokio::test]
async fn stop_ends_the_run_of_the_build() {
    let service = Service::start();
    let runner = service.runner();
    service.hold();
    let handle = runner
        .start(invocation("revenue_b3", DbtCommand::Run))
        .await
        .unwrap();
    let busy = runner
        .start(invocation("revenue_b4", DbtCommand::Run))
        .await
        .unwrap_err();
    assert!(failed(&busy).contains("busy"), "{busy}");
    runner.stop("revenue_b9").await.unwrap();
    assert_eq!(runner.poll(&handle).await, Ok(RunnerState::Running));
    runner.stop("revenue_b3").await.unwrap();
    assert_eq!(runner.poll(&handle).await, Err(RunnerError::Lost));
}

#[tokio::test]
async fn a_wrong_token_is_a_failure_that_does_not_show_a_token() {
    let service = Service::start();
    let runner = ServiceRunner::new(
        &format!("http://127.0.0.1:{}/", service.port),
        Secret::new("another-test-only-token-0123456789".to_owned()),
    );
    let error = runner
        .start(invocation("revenue_b5", DbtCommand::Run))
        .await
        .unwrap_err();
    assert!(failed(&error).contains("unauthorized"), "{error}");
    failed(&runner.poll(&RunnerHandle("x".into())).await.unwrap_err());
    assert!(!format!("{error} {runner:?}").contains("another-test-only-token"));
}

/// Something else that answers 404 at the address (a proxy, a wrong port) has not lost a run:
/// starting dbt again because of it could run two builds at once.
#[tokio::test]
async fn a_404_of_something_else_is_not_a_lost_run() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, axum::Router::new()).await });
    let runner = ServiceRunner::new(&format!("http://{address}"), Secret::new(TOKEN.to_owned()));
    let error = runner.poll(&RunnerHandle("x".into())).await.unwrap_err();
    assert!(failed(&error).contains("404"), "{error}");
}
