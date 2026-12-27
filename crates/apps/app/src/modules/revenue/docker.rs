//! The Docker [`DbtRunner`] (plan DT7c D12): the `wrapt-dbt` image run through the `docker` CLI
//! with `tokio::process::Command`, no client library.
//!
//! One invocation is one detached container, `wrapt-dbt-<build database>`. The password of the
//! ClickHouse user never appears in an argument list: `docker run` gets `-e
//! DBT_CLICKHOUSE_PASSWORD` (the name only) and the value is in the environment of the `docker`
//! child process. The image writes `target/` to `/tmp/dbt/target` (`DBT_TARGET_PATH` of
//! `images/dbt/Dockerfile`), where `docker cp` reads `manifest.json` and `run_results.json`.

use std::collections::BTreeMap;
use std::process::Stdio;

use async_trait::async_trait;
use tokio::process::Command;
use wrapt_revenue::{Artefacts, DbtInvocation, DbtRunner, RunnerError, RunnerHandle, RunnerState};

use crate::config::RevenueDbtConfig;

/// Where the image leaves dbt's artefacts.
const TARGET_DIR: &str = "/tmp/dbt/target";
/// The environment variable that carries the ClickHouse password into the container.
const PASSWORD_VAR: &str = "DBT_CLICKHOUSE_PASSWORD";
/// Prefix of the variables that carry ClickHouse session settings into the dbt profile
/// (`DBT_CLICKHOUSE_SETTING_MAX_THREADS`, ...).
const SETTING_PREFIX: &str = "DBT_CLICKHOUSE_SETTING_";

/// Where and how containers are started.
#[derive(Debug, Clone)]
pub struct DockerSettings {
    /// The image, `wrapt-dbt:<tag>`.
    pub image: String,
    /// The network the container joins (the default bridge when `None`).
    pub network: Option<String>,
    /// ClickHouse host as the container sees it.
    pub host: String,
    /// ClickHouse HTTP port.
    pub port: u16,
    /// ClickHouse user.
    pub user: String,
    /// The environment variable of this process that holds the password.
    pub password_env: Option<String>,
}

impl DockerSettings {
    /// The settings of `[revenue.dbt]`, or why the Docker runner cannot be built from them.
    ///
    /// # Errors
    /// Names the missing key.
    pub fn from_config(config: &RevenueDbtConfig) -> Result<Self, &'static str> {
        Ok(Self {
            image: config.image.clone().ok_or("image")?,
            network: config.network.clone(),
            host: config.host.clone().ok_or("host")?,
            port: config.port.unwrap_or(8123),
            user: config.user.clone().unwrap_or_else(|| "default".to_owned()),
            password_env: config.password_env.clone(),
        })
    }
}

/// How a docker command failed.
enum DockerFailure {
    /// The process could not be started (no executable, no permission): nothing was asked of a
    /// daemon, so nothing is known about any container.
    Launch(String),
    /// The command ran and exited nonzero; the text is its standard error.
    Exit(String),
}

/// Whether the standard error of a failed `docker inspect` says the container does not exist
/// (the daemon's own answer).
fn container_is_gone(stderr: &str) -> bool {
    stderr.contains("No such object") || stderr.contains("No such container")
}

/// Reads an environment variable by name.
type EnvLookup = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Runs dbt in Docker.
#[derive(Clone)]
pub struct DockerRunner {
    settings: DockerSettings,
    /// The executable, `docker`; a test points it at a stub.
    program: String,
    /// Where the password comes from: this process's environment; a test supplies a value.
    lookup: EnvLookup,
}

impl std::fmt::Debug for DockerRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DockerRunner")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

fn container_name(build_db: &str) -> String {
    let clean: String = build_db
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("wrapt-dbt-{clean}")
}

impl DockerRunner {
    /// A runner over `settings`, using the `docker` on the `PATH`.
    #[must_use]
    pub fn new(settings: DockerSettings) -> Self {
        Self {
            settings,
            program: "docker".to_owned(),
            lookup: std::sync::Arc::new(|name| std::env::var(name).ok()),
        }
    }

    /// The arguments of `docker run` for an invocation. Secrets are not among them: the password
    /// is passed by name, its value travels in the child's environment.
    #[must_use]
    pub fn run_args(&self, invocation: &DbtInvocation) -> Vec<String> {
        let s = &self.settings;
        let mut args: Vec<String> = vec![
            "run".into(),
            "-d".into(),
            "--name".into(),
            container_name(&invocation.build_db),
        ];
        if let Some(network) = &s.network {
            args.extend(["--network".into(), network.clone()]);
        }
        let mut env = |name: &str, value: String| {
            args.extend(["-e".into(), format!("{name}={value}")]);
        };
        env("DBT_BUILD_SCHEMA", invocation.build_db.clone());
        env("DBT_REPORTING_TIMEZONE", invocation.timezone.clone());
        env("DBT_CLICKHOUSE_HOST", s.host.clone());
        env("DBT_CLICKHOUSE_PORT", s.port.to_string());
        env("DBT_CLICKHOUSE_USER", s.user.clone());
        for (name, value) in &invocation.settings {
            env(
                &format!("{SETTING_PREFIX}{}", name.to_uppercase()),
                value.clone(),
            );
        }
        if s.password_env.is_some() {
            args.extend(["-e".into(), PASSWORD_VAR.into()]);
        }
        args.push(s.image.clone());
        args.extend(invocation.command.args());
        args.extend(["--vars".into(), vars_json(&invocation.vars)]);
        args
    }

    /// Runs the docker CLI; `password` is placed in the child's environment only.
    async fn docker(&self, args: &[String], password: Option<&str>) -> Result<String, RunnerError> {
        self.docker_raw(args, password)
            .await
            .map_err(|e| self.failed(e))
    }

    fn failed(&self, failure: DockerFailure) -> RunnerError {
        RunnerError::Failed(match failure {
            DockerFailure::Launch(why) => format!("cannot run {}: {why}", self.program),
            DockerFailure::Exit(detail) => format!("docker failed: {detail}"),
        })
    }

    /// [`docker`](Self::docker) telling a command that could not be launched (no executable)
    /// from one that ran and failed (the daemon answered with a nonzero exit).
    async fn docker_raw(
        &self,
        args: &[String],
        password: Option<&str>,
    ) -> Result<String, DockerFailure> {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(password) = password {
            command.env(PASSWORD_VAR, password);
        }
        let output = command
            .output()
            .await
            .map_err(|e| DockerFailure::Launch(e.to_string()))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(DockerFailure::Exit(
                stderr.trim().chars().take(300).collect(),
            ))
        }
    }

    fn password(&self) -> Result<Option<String>, RunnerError> {
        match &self.settings.password_env {
            None => Ok(None),
            Some(name) => (self.lookup)(name).map(Some).ok_or_else(|| {
                RunnerError::Failed(format!("the environment variable {name} is not set"))
            }),
        }
    }
}

/// The `--vars` argument: a JSON object, which dbt reads as YAML.
fn vars_json(vars: &BTreeMap<String, String>) -> String {
    serde_json::to_string(vars).unwrap_or_else(|_| "{}".to_owned())
}

#[async_trait]
impl DbtRunner for DockerRunner {
    fn configured(&self) -> bool {
        true
    }

    async fn start(&self, invocation: DbtInvocation) -> Result<RunnerHandle, RunnerError> {
        let name = container_name(&invocation.build_db);
        let password = self.password()?;
        // A container left by a crashed attempt of the same build would block the name.
        let _ = self
            .docker(&["rm".into(), "-f".into(), "-v".into(), name.clone()], None)
            .await;
        self.docker(&self.run_args(&invocation), password.as_deref())
            .await?;
        Ok(RunnerHandle(name))
    }

    async fn poll(&self, handle: &RunnerHandle) -> Result<RunnerState, RunnerError> {
        let state = self
            .docker_raw(
                &[
                    "inspect".into(),
                    "-f".into(),
                    "{{.State.Status}} {{.State.ExitCode}}".into(),
                    handle.0.clone(),
                ],
                None,
            )
            .await;
        match state {
            Ok(text) => parse_state(&text),
            Err(DockerFailure::Exit(detail)) if container_is_gone(&detail) => {
                Err(RunnerError::Lost)
            }
            Err(failure) => Err(self.failed(failure)),
        }
    }

    async fn artefacts(&self, handle: &RunnerHandle) -> Result<Artefacts, RunnerError> {
        let dir = std::env::temp_dir().join(format!("wrapt-dbt-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| RunnerError::Failed(e.to_string()))?;
        let result = async {
            let mut files = Vec::new();
            for file in ["manifest.json", "run_results.json"] {
                let to = dir.join(file);
                self.docker(
                    &[
                        "cp".into(),
                        format!("{}:{TARGET_DIR}/{file}", handle.0),
                        to.to_string_lossy().into_owned(),
                    ],
                    None,
                )
                .await?;
                files.push(
                    tokio::fs::read(&to)
                        .await
                        .map_err(|e| RunnerError::Failed(e.to_string()))?,
                );
            }
            let run_results = files.pop().unwrap_or_default();
            let manifest = files.pop().unwrap_or_default();
            Ok(Artefacts {
                manifest,
                run_results,
            })
        }
        .await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
        result
    }

    async fn cleanup(&self, handle: &RunnerHandle) -> Result<(), RunnerError> {
        self.docker(
            &["rm".into(), "-f".into(), "-v".into(), handle.0.clone()],
            None,
        )
        .await
        .map(|_| ())
    }

    async fn stop(&self, build_db: &str) -> Result<(), RunnerError> {
        let name = container_name(build_db);
        // `rm -f` kills a running container and removes it; a missing one is not an error.
        let _ = self
            .docker(&["rm".into(), "-f".into(), "-v".into(), name.clone()], None)
            .await;
        // Confirm: the container is gone, or no longer running. Bounded.
        for attempt in 0..20 {
            let state = self
                .docker_raw(
                    &[
                        "inspect".into(),
                        "-f".into(),
                        "{{.State.Status}} {{.State.ExitCode}}".into(),
                        name.clone(),
                    ],
                    None,
                )
                .await;
            match state {
                // The daemon says the container does not exist: it is gone. Anything else that
                // fails (no docker executable, the daemon is down) proves nothing, so it is
                // retried and then fails.
                Err(DockerFailure::Exit(detail)) if container_is_gone(&detail) => return Ok(()),
                Err(_) => {}
                // Only a recognised terminal state counts as ended; unparsable output or a state
                // this code does not know proves nothing.
                Ok(text) => {
                    if matches!(parse_state(&text), Ok(RunnerState::Exited { .. })) {
                        return Ok(());
                    }
                }
            }
            if attempt == 0 {
                let _ = self.docker(&["kill".into(), name.clone()], None).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(RunnerError::Failed(format!(
            "the dbt invocation of {build_db} still runs"
        )))
    }
}

/// `docker inspect` state text, `<status> <exit code>`.
fn parse_state(text: &str) -> Result<RunnerState, RunnerError> {
    let mut parts = text.split_whitespace();
    let status = parts.next().unwrap_or_default();
    let code: i32 = parts.next().and_then(|c| c.parse().ok()).unwrap_or(0);
    match status {
        "created" | "running" | "restarting" | "paused" => Ok(RunnerState::Running),
        "exited" | "dead" => Ok(RunnerState::Exited { code }),
        other => Err(RunnerError::Failed(format!(
            "unexpected container state '{other}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use wrapt_revenue::{DbtCommand, isolation_settings};

    fn settings() -> DockerSettings {
        DockerSettings {
            image: "wrapt-dbt:abc123def456".into(),
            network: Some("harness_default".into()),
            host: "clickhouse".into(),
            port: 8123,
            user: "revenue_build".into(),
            password_env: Some("WRAPT_TEST_DBT_PASSWORD".into()),
        }
    }

    fn invocation(command: DbtCommand) -> DbtInvocation {
        DbtInvocation {
            build_db: "revenue_b12".into(),
            command,
            vars: BTreeMap::from([("raw_cutoff".to_owned(), "2026-07-01 09:58:00".to_owned())]),
            timezone: "Europe/London".into(),
            settings: isolation_settings(),
        }
    }

    #[test]
    fn the_run_arguments_carry_schema_timezone_vars_and_settings_but_no_secret() {
        let runner = DockerRunner::new(settings());
        insta::assert_json_snapshot!(
            "docker_run_args_run",
            runner.run_args(&invocation(DbtCommand::Run))
        );
        insta::assert_json_snapshot!(
            "docker_run_args_nightly_build",
            runner.run_args(&invocation(DbtCommand::Build {
                exclude: "tag:real_data".into()
            }))
        );
        insta::assert_json_snapshot!(
            "docker_run_args_critical_tests",
            runner.run_args(&invocation(DbtCommand::Test {
                select: "tag:critical".into()
            }))
        );
    }

    #[test]
    fn a_runner_without_a_password_variable_passes_no_password_flag() {
        let runner = DockerRunner::new(DockerSettings {
            password_env: None,
            network: None,
            ..settings()
        });
        let args = runner.run_args(&invocation(DbtCommand::Run));
        assert!(!args.iter().any(|a| a.contains("PASSWORD")));
        assert!(!args.contains(&"--network".to_owned()));
    }

    #[test]
    fn container_state_is_read_from_docker_inspect() {
        assert_eq!(parse_state("running 0").unwrap(), RunnerState::Running);
        assert_eq!(parse_state("created 0").unwrap(), RunnerState::Running);
        assert_eq!(
            parse_state("exited 1").unwrap(),
            RunnerState::Exited { code: 1 }
        );
        assert_eq!(
            parse_state("exited 0").unwrap(),
            RunnerState::Exited { code: 0 }
        );
        assert!(parse_state("").is_err());
    }

    #[test]
    fn container_names_are_docker_safe() {
        assert_eq!(container_name("revenue_b12"), "wrapt-dbt-revenue_b12");
        assert_eq!(container_name("a b/c"), "wrapt-dbt-a_b_c");
    }

    /// A stub `docker` that records its arguments and environment shows that the password value
    /// reaches the child through the environment and never through the argument list.
    #[tokio::test]
    async fn the_password_travels_in_the_child_environment_not_in_arguments() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let stub = dir.path().join("docker");
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {o}/args.$1\nprintf '%s' \"$DBT_CLICKHOUSE_PASSWORD\" > {o}/pw.$1\necho started\n",
                o = out.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let var = "WRAPT_TEST_DBT_PASSWORD_STUB";
        let mut runner = DockerRunner::new(DockerSettings {
            password_env: Some(var.into()),
            ..settings()
        });
        runner.program = stub.to_string_lossy().into_owned();
        let present = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag = present.clone();
        runner.lookup = std::sync::Arc::new(move |name| {
            (name == var && flag.load(std::sync::atomic::Ordering::SeqCst))
                .then(|| "pw-not-a-real-secret-0001".to_owned())
        });
        let handle = runner.start(invocation(DbtCommand::Run)).await.unwrap();
        assert_eq!(handle.0, "wrapt-dbt-revenue_b12");
        let args = std::fs::read_to_string(out.join("args.run")).unwrap();
        let pw = std::fs::read_to_string(out.join("pw.run")).unwrap();
        assert!(!args.contains("pw-not-a-real-secret-0001"));
        assert!(args.contains("DBT_CLICKHOUSE_PASSWORD\n"));
        assert_eq!(pw, "pw-not-a-real-secret-0001");
        // A missing variable fails before docker is called.
        present.store(false, std::sync::atomic::Ordering::SeqCst);
        let error = runner.start(invocation(DbtCommand::Run)).await.unwrap_err();
        assert!(matches!(error, RunnerError::Failed(m) if m.contains(var)));
    }

    /// A `docker` stub whose script is `body` (the arguments arrive as `$1`...).
    fn stub_runner(body: &str) -> (tempfile::TempDir, DockerRunner) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let stub = dir.path().join("docker");
        std::fs::write(&stub, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut runner = DockerRunner::new(settings());
        runner.program = stub.to_string_lossy().into_owned();
        (dir, runner)
    }

    /// A docker that cannot even be launched proves nothing about the
    /// container, so `stop` must fail instead of confirming it gone.
    #[tokio::test(start_paused = true)]
    async fn stop_fails_when_the_docker_executable_is_missing() {
        let mut runner = DockerRunner::new(settings());
        runner.program = "/nonexistent-dir/docker".into();
        let error = runner.stop("revenue_b7").await.unwrap_err();
        assert!(matches!(error, RunnerError::Failed(m) if m.contains("still runs")));
    }

    /// Inspect output that is not a state proves nothing either.
    #[tokio::test(start_paused = true)]
    async fn stop_fails_on_inspect_output_it_does_not_recognise() {
        let (_dir, runner) =
            stub_runner("case \"$1\" in inspect) echo 'garbage' ;; *) exit 0 ;; esac");
        assert!(runner.stop("revenue_b7").await.is_err());
        let (_dir, runner) = stub_runner("case \"$1\" in inspect) echo '' ;; *) exit 0 ;; esac");
        assert!(runner.stop("revenue_b7").await.is_err());
    }

    /// `poll` says "lost" only when the daemon itself does not know the container. A daemon that
    /// does not answer may still run it.
    #[tokio::test]
    async fn poll_tells_a_container_that_is_gone_from_a_docker_that_does_not_answer() {
        let handle = RunnerHandle("wrapt-dbt-revenue_b7".into());
        let (_dir, runner) = stub_runner("echo 'Error: No such object: x' >&2; exit 1");
        assert_eq!(runner.poll(&handle).await, Err(RunnerError::Lost));
        let (_dir, runner) = stub_runner("echo 'Cannot connect to the Docker daemon' >&2; exit 1");
        assert!(matches!(
            runner.poll(&handle).await,
            Err(RunnerError::Failed(_))
        ));
    }

    /// The daemon's own "No such object" and an exited container both end the stop.
    #[tokio::test(start_paused = true)]
    async fn stop_accepts_a_container_the_daemon_says_is_gone_or_exited() {
        let (_dir, runner) = stub_runner(
            "case \"$1\" in inspect) echo 'Error: No such object: x' >&2; exit 1 ;; *) exit 0 ;; esac",
        );
        runner.stop("revenue_b7").await.unwrap();
        let (_dir, runner) =
            stub_runner("case \"$1\" in inspect) echo 'exited 137' ;; *) exit 0 ;; esac");
        runner.stop("revenue_b7").await.unwrap();
    }
}
