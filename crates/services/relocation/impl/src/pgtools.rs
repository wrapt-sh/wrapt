//! `pg_dump` and `pg_restore` as child processes (plan D4, D6 step 5).
//!
//! * The connection reaches the child **only through its environment** (`PGHOST`, `PGPORT`,
//!   `PGUSER`, `PGPASSWORD`, `PGDATABASE`, `PGSSLMODE`), never through argv, so no secret shows
//!   in a process list. The connection URL is parsed with the `url` crate.
//! * Data streams through the child's stdout (dump) or stdin (restore): no temporary files, so
//!   the CI shim that runs the tools in a container works.
//! * stderr is captured (bounded), redacted (passwords, `password=...`, URLs with credentials)
//!   and cut to [`STDERR_LIMIT`] bytes before it becomes part of an error.
//! * A test hook ([`ArgvLog`]) records the argv of every spawn.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use regex::Regex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;
use wrapt_config::Secret;

/// The most stderr text an error keeps (plan D4: the first 2 KiB).
pub const STDERR_LIMIT: usize = 2048;
/// How much stderr is read before the rest is drained and dropped.
const STDERR_READ: usize = 64 * 1024;

/// What running a Postgres tool can fail with.
#[derive(Debug, thiserror::Error)]
pub enum PgToolError {
    /// The connection URL is unusable (the message never echoes it).
    #[error("the connection URL is not usable: {0}")]
    BadUrl(&'static str),
    /// A schema name is not a plain identifier.
    #[error("bad schema name")]
    BadSchema,
    /// The tool is not installed where it was looked for.
    #[error("{tool} is not installed (looked in {looked_in})")]
    Missing {
        /// `pg_dump` or `pg_restore`.
        tool: &'static str,
        /// The directory, or `PATH`.
        looked_in: String,
    },
    /// The tool could not be started or its pipes failed.
    #[error("{tool}: {message}")]
    Io {
        /// The tool.
        tool: &'static str,
        /// What went wrong, without secrets.
        message: String,
    },
    /// The tool exited unsuccessfully.
    #[error("{tool} failed (exit {code}): {stderr}")]
    Failed {
        /// The tool.
        tool: &'static str,
        /// The exit code, or `signal` when it was killed.
        code: String,
        /// The redacted, truncated stderr.
        stderr: String,
    },
}

/// A Postgres connection, built from a URL. `Debug` never shows the password.
pub struct PgConn {
    host: String,
    port: u16,
    user: String,
    password: Option<Secret>,
    database: String,
    sslmode: Option<String>,
    role: Option<String>,
}

impl std::fmt::Debug for PgConn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgConn")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("database", &self.database)
            .finish_non_exhaustive()
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

const SSL_MODES: [&str; 6] = [
    "disable",
    "allow",
    "prefer",
    "require",
    "verify-ca",
    "verify-full",
];

impl PgConn {
    /// Parses `postgres://user:password@host:port/database?sslmode=...`.
    ///
    /// # Errors
    /// [`PgToolError::BadUrl`] for an unusable URL (the text names the problem, never the value).
    pub fn from_url(url: &Secret) -> Result<Self, PgToolError> {
        let parsed = url::Url::parse(url.expose()).map_err(|_| PgToolError::BadUrl("not a URL"))?;
        if !matches!(parsed.scheme(), "postgres" | "postgresql") {
            return Err(PgToolError::BadUrl("the scheme is not postgres"));
        }
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or(PgToolError::BadUrl("no host"))?
            .trim_matches(['[', ']'])
            .to_owned();
        let user = percent_decode(parsed.username()).ok_or(PgToolError::BadUrl("bad user"))?;
        if user.is_empty() {
            return Err(PgToolError::BadUrl("no user"));
        }
        let password = match parsed.password() {
            Some(p) => Some(Secret::new(
                percent_decode(p).ok_or(PgToolError::BadUrl("bad password"))?,
            )),
            None => None,
        };
        let database = percent_decode(parsed.path().trim_start_matches('/'))
            .filter(|d| !d.is_empty())
            .ok_or(PgToolError::BadUrl("no database"))?;
        let sslmode = parsed
            .query_pairs()
            .find(|(k, _)| k == "sslmode")
            .map(|(_, v)| v.into_owned());
        if let Some(mode) = &sslmode
            && !SSL_MODES.contains(&mode.as_str())
        {
            return Err(PgToolError::BadUrl("unknown sslmode"));
        }
        Ok(Self {
            host,
            port: parsed.port().unwrap_or(5432),
            user,
            password,
            database,
            sslmode,
            role: None,
        })
    }

    /// Run the tool `SET ROLE <role>` after connecting (`--role`): the restore creates every
    /// object as that role, so a cluster superuser's restore is still owned by the migrator.
    ///
    /// # Errors
    /// [`PgToolError::BadSchema`] when `role` is not a plain identifier.
    pub fn with_role(mut self, role: &str) -> Result<Self, PgToolError> {
        if !is_identifier(role) {
            return Err(PgToolError::BadSchema);
        }
        self.role = Some(role.to_owned());
        Ok(self)
    }

    /// The database name (not a secret; `pg_restore` needs it as `-d`).
    #[must_use]
    pub fn database(&self) -> &str {
        &self.database
    }

    /// The `PG*` variables of the child. The password is here and nowhere else.
    fn env(&self) -> Vec<(&'static str, String)> {
        let mut env = vec![
            ("PGHOST", self.host.clone()),
            ("PGPORT", self.port.to_string()),
            ("PGUSER", self.user.clone()),
            ("PGDATABASE", self.database.clone()),
        ];
        if let Some(p) = &self.password {
            env.push(("PGPASSWORD", p.expose().to_owned()));
        }
        if let Some(mode) = &self.sslmode {
            env.push(("PGSSLMODE", mode.clone()));
        }
        env
    }

    /// Every value the connection holds that must never appear in text: for redaction.
    fn secrets(&self) -> Vec<String> {
        self.password
            .iter()
            .map(|p| p.expose().to_owned())
            .filter(|p| p.len() >= 4)
            .collect()
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= 63
}

/// The argv of every process [`PgTools`] spawned (a test hook): program path first.
#[derive(Debug, Clone, Default)]
pub struct ArgvLog(Arc<Mutex<Vec<Vec<String>>>>);

impl ArgvLog {
    /// The recorded argvs, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn record(&self, argv: Vec<String>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(argv);
    }
}

/// Runs the Postgres client tools from a configured directory, or from `PATH`.
#[derive(Debug, Clone, Default)]
pub struct PgTools {
    bin_dir: Option<PathBuf>,
    log: Option<ArgvLog>,
}

// The patterns are literals covered by the tests: failing to compile one is a build bug.
#[allow(clippy::expect_used)]
static URL_CREDENTIALS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)([a-z][a-z0-9+.\-]*://)[^\s/@]*@").expect("literal pattern"));
#[allow(clippy::expect_used)]
static PASSWORD_PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(password|passwd|pwd|pgpassword)\b(\s*[=:]\s*)('[^']*'|"[^"]*"|\S+)"#)
        .expect("literal pattern")
});

/// Removes secrets from tool output: credentials in URLs, `password=...` pairs, and every value
/// in `secrets`; then keeps at most [`STDERR_LIMIT`] bytes (cut at a character boundary).
#[must_use]
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = URL_CREDENTIALS.replace_all(text, "${1}***@").into_owned();
    out = PASSWORD_PAIR.replace_all(&out, "${1}${2}***").into_owned();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        out = out.replace(secret.as_str(), "***");
    }
    if out.len() > STDERR_LIMIT {
        let mut end = STDERR_LIMIT;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

impl PgTools {
    /// Tools from `bin_dir`, or from `PATH` when `None` (`[relocation] pg_bin_dir`).
    #[must_use]
    pub fn new(bin_dir: Option<PathBuf>) -> Self {
        Self { bin_dir, log: None }
    }

    /// Records the argv of every spawn into `log` (tests assert no secret is in it).
    #[must_use]
    pub fn with_argv_log(mut self, log: ArgvLog) -> Self {
        self.log = Some(log);
        self
    }

    fn program(&self, tool: &str) -> PathBuf {
        match &self.bin_dir {
            Some(dir) => dir.join(tool),
            None => PathBuf::from(tool),
        }
    }

    fn command(&self, tool: &'static str, conn: &PgConn, args: &[String]) -> Command {
        let program = self.program(tool);
        if let Some(log) = &self.log {
            let mut argv = vec![program.to_string_lossy().into_owned()];
            argv.extend(args.iter().cloned());
            log.record(argv);
        }
        let mut cmd = Command::new(&program);
        cmd.args(args);
        for name in [
            "PGSERVICE",
            "PGSERVICEFILE",
            "PGPASSFILE",
            "PGOPTIONS",
            "PGPASSWORD",
        ] {
            cmd.env_remove(name);
        }
        cmd.envs(conn.env());
        cmd.kill_on_drop(true);
        cmd
    }

    fn spawn_error(&self, tool: &'static str, e: &std::io::Error) -> PgToolError {
        if e.kind() == std::io::ErrorKind::NotFound {
            PgToolError::Missing {
                tool,
                looked_in: self
                    .bin_dir
                    .as_ref()
                    .map_or_else(|| "PATH".to_owned(), |d| d.display().to_string()),
            }
        } else {
            PgToolError::Io {
                tool,
                message: format!("could not start: {}", e.kind()),
            }
        }
    }

    /// Dumps the given schemas in custom format into `out`: `pg_dump --format=custom --no-owner
    /// -n <schema>...`. Returns the bytes written.
    ///
    /// # Errors
    /// [`PgToolError`]; a failing tool's stderr is redacted into the error.
    pub async fn dump<W: AsyncWrite + Unpin + Send>(
        &self,
        conn: &PgConn,
        schemas: &[&str],
        out: &mut W,
    ) -> Result<u64, PgToolError> {
        const TOOL: &str = "pg_dump";
        if schemas.is_empty() || !schemas.iter().all(|s| is_identifier(s)) {
            return Err(PgToolError::BadSchema);
        }
        let mut args: Vec<String> = ["--format=custom", "--no-owner", "--no-password"]
            .map(str::to_owned)
            .into();
        if let Some(role) = &conn.role {
            args.push(format!("--role={role}"));
        }
        for schema in schemas {
            args.push("-n".to_owned());
            args.push((*schema).to_owned());
        }
        let mut cmd = self.command(TOOL, conn, &args);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| self.spawn_error(TOOL, &e))?;
        let io_err = |message: &str| PgToolError::Io {
            tool: TOOL,
            message: message.to_owned(),
        };
        let mut stdout = child.stdout.take().ok_or_else(|| io_err("no stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| io_err("no stderr"))?;
        let stderr_task = tokio::spawn(read_bounded(stderr));
        let copied = tokio::io::copy(&mut stdout, out).await;
        if copied.is_err() {
            let _ = child.kill().await;
        }
        let status = child.wait().await.map_err(|_| io_err("wait failed"))?;
        let stderr_text = stderr_task.await.unwrap_or_default();
        finish(TOOL, status, &stderr_text, conn)?;
        copied.map_err(|e| PgToolError::Io {
            tool: TOOL,
            message: format!("writing the dump failed: {}", e.kind()),
        })
    }

    /// Restores a custom-format dump read from `input`: `pg_restore --single-transaction
    /// --exit-on-error --no-owner -d <database>`. A failure rolls the whole restore back.
    ///
    /// # Errors
    /// [`PgToolError`]; a failing tool's stderr is redacted into the error.
    pub async fn restore<R: AsyncRead + Unpin + Send>(
        &self,
        conn: &PgConn,
        input: &mut R,
    ) -> Result<u64, PgToolError> {
        self.restore_part(conn, None, input).await
    }

    /// Restores the contents of one schema into that schema, which exists and is empty. Otherwise
    /// as [`restore`](Self::restore).
    ///
    /// # Errors
    /// [`PgToolError`].
    pub async fn restore_schema<R: AsyncRead + Unpin + Send>(
        &self,
        conn: &PgConn,
        schema: &str,
        input: &mut R,
    ) -> Result<u64, PgToolError> {
        self.restore_part(conn, Some(schema), input).await
    }

    async fn restore_part<R: AsyncRead + Unpin + Send>(
        &self,
        conn: &PgConn,
        schema: Option<&str>,
        input: &mut R,
    ) -> Result<u64, PgToolError> {
        const TOOL: &str = "pg_restore";
        let mut args: Vec<String> = [
            "--single-transaction",
            "--exit-on-error",
            "--no-owner",
            "--no-password",
        ]
        .map(str::to_owned)
        .into();
        if let Some(role) = &conn.role {
            args.push(format!("--role={role}"));
        }
        if let Some(schema) = schema {
            if !is_identifier(schema) {
                return Err(PgToolError::BadSchema);
            }
            args.push(format!("--schema={schema}"));
        }
        // `pg_restore` writes a script to stdout unless it is told which database to restore
        // into; the name is not a secret.
        args.push("-d".to_owned());
        args.push(conn.database.clone());
        let mut cmd = self.command(TOOL, conn, &args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| self.spawn_error(TOOL, &e))?;
        let io_err = |message: &str| PgToolError::Io {
            tool: TOOL,
            message: message.to_owned(),
        };
        let mut stdin = child.stdin.take().ok_or_else(|| io_err("no stdin"))?;
        let stderr = child.stderr.take().ok_or_else(|| io_err("no stderr"))?;
        let stderr_task = tokio::spawn(read_bounded(stderr));
        let copied = tokio::io::copy(input, &mut stdin).await;
        let _ = stdin.shutdown().await;
        drop(stdin);
        let status = child.wait().await.map_err(|_| io_err("wait failed"))?;
        let stderr_text = stderr_task.await.unwrap_or_default();
        // A tool that exited with an error explains itself better than the broken pipe it left.
        finish(TOOL, status, &stderr_text, conn)?;
        copied.map_err(|e| PgToolError::Io {
            tool: TOOL,
            message: format!("reading the dump failed: {}", e.kind()),
        })
    }
}

/// Reads stderr up to [`STDERR_READ`] bytes and drains the rest, so the child never blocks.
async fn read_bounded<R: AsyncRead + Unpin>(mut reader: R) -> String {
    let mut kept = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < STDERR_READ {
                    let take = n.min(STDERR_READ - kept.len());
                    kept.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

fn finish(
    tool: &'static str,
    status: std::process::ExitStatus,
    stderr: &str,
    conn: &PgConn,
) -> Result<(), PgToolError> {
    if status.success() {
        return Ok(());
    }
    Err(PgToolError::Failed {
        tool,
        code: status
            .code()
            .map_or_else(|| "signal".to_owned(), |c| c.to_string()),
        stderr: redact(stderr, &conn.secrets()),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_url_is_parsed_into_environment_pieces() {
        let url = Secret::new(
            "postgres://harness_migrator:p%40ss%2Fw0rd@db.example:6543/work%20place?sslmode=require&x=1",
        );
        let conn = PgConn::from_url(&url).unwrap();
        let env: std::collections::BTreeMap<_, _> = conn.env().into_iter().collect();
        assert_eq!(env["PGHOST"], "db.example");
        assert_eq!(env["PGPORT"], "6543");
        assert_eq!(env["PGUSER"], "harness_migrator");
        assert_eq!(env["PGPASSWORD"], "p@ss/w0rd");
        assert_eq!(env["PGDATABASE"], "work place");
        assert_eq!(env["PGSSLMODE"], "require");
        // The password never shows in Debug.
        assert!(!format!("{conn:?}").contains("w0rd"));
    }

    #[test]
    fn a_url_without_a_password_port_or_sslmode_uses_defaults() {
        let conn = PgConn::from_url(&Secret::new("postgresql://u@localhost/d")).unwrap();
        let env: std::collections::BTreeMap<_, _> = conn.env().into_iter().collect();
        assert_eq!(env["PGPORT"], "5432");
        assert!(!env.contains_key("PGPASSWORD"));
        assert!(!env.contains_key("PGSSLMODE"));
    }

    #[test]
    fn unusable_urls_are_refused_without_echoing_them() {
        for bad in [
            "not a url",
            "http://u:p@h/d",
            "postgres://h/d",
            "postgres://u:secretvalue@h",
            "postgres://u:secretvalue@h/d?sslmode=bogus",
            "postgres://u:%zz@h/d",
        ] {
            let err = PgConn::from_url(&Secret::new(bad)).unwrap_err().to_string();
            assert!(!err.contains("secretvalue"), "{err}");
        }
    }

    #[test]
    fn redaction_removes_passwords_urls_and_known_secrets() {
        let secrets = vec!["hunter2hunter2".to_owned()];
        let cases = [
            "pg_dump: error: connection to server at \"db\" failed: password=hunter2 is wrong",
            "could not connect to postgres://user:hunter2hunter2@db.example:5432/app",
            "PGPASSWORD=hunter2 pg_dump",
            "password = 'my secret'",
            "FATAL: password authentication failed for user \"u\" (hunter2hunter2)",
        ];
        for text in cases {
            let out = redact(text, &secrets);
            assert!(!out.contains("hunter2"), "{out}");
            assert!(!out.contains("my secret"), "{out}");
        }
        assert_eq!(
            redact("see postgres://user:pw@db/x now", &[]),
            "see postgres://***@db/x now"
        );
        // Ordinary text survives.
        assert_eq!(
            redact("relation \"a\" already exists", &secrets),
            "relation \"a\" already exists"
        );
    }

    #[test]
    fn redaction_keeps_at_most_two_kib_at_a_character_boundary() {
        let long = "é".repeat(3000);
        let out = redact(&long, &[]);
        assert!(out.len() <= STDERR_LIMIT);
        assert!(out.len() >= STDERR_LIMIT - 1);
        assert!(out.chars().all(|c| c == 'é'));
    }

    #[test]
    fn schema_names_must_be_plain_identifiers() {
        for ok in ["identity", "fx_widgets", "a1"] {
            assert!(is_identifier(ok));
        }
        for bad in ["", "-n", "Ab", "a b", "1a", "a;b", "a\"b"] {
            assert!(!is_identifier(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_missing_tool_names_the_directory_it_looked_in() {
        let tools = PgTools::new(Some(PathBuf::from("/nonexistent-wrapt-pg-bin")));
        let conn = PgConn::from_url(&Secret::new("postgres://u:pw@h/d")).unwrap();
        let mut sink = Vec::new();
        let err = tools
            .dump(&conn, &["identity"], &mut sink)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, PgToolError::Missing { tool: "pg_dump", looked_in } if looked_in == "/nonexistent-wrapt-pg-bin"),
            "{err}"
        );
    }

    /// A tool that fails and prints the password: the error carries only the redacted text and
    /// the argv holds no secret.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failing_tool_has_its_stderr_redacted_and_its_argv_free_of_secrets() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let script = "#!/bin/sh\necho \"connection to postgres://u:$PGPASSWORD@$PGHOST failed, password=$PGPASSWORD\" >&2\nexit 3\n";
        for tool in ["pg_dump", "pg_restore"] {
            let path = dir.path().join(tool);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let log = ArgvLog::default();
        let tools = PgTools::new(Some(dir.path().to_path_buf())).with_argv_log(log.clone());
        let conn = PgConn::from_url(&Secret::new(
            "postgres://dbuser:s3cr3t-pw-value@db.example:5432/app",
        ))
        .unwrap();
        let mut sink = Vec::new();
        let err = tools
            .dump(&conn, &["identity", "tasks"], &mut sink)
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("exit 3"), "{text}");
        assert!(!text.contains("s3cr3t-pw-value"), "{text}");
        let mut input: &[u8] = b"PGDMP";
        let err = tools.restore(&conn, &mut input).await.unwrap_err();
        assert!(!err.to_string().contains("s3cr3t-pw-value"));
        for argv in log.calls() {
            let joined = argv.join(" ");
            assert!(!joined.contains("s3cr3t-pw-value"), "{joined}");
            assert!(!joined.contains("dbuser"), "{joined}");
            assert!(!joined.contains("db.example"), "{joined}");
        }
        let calls = log.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].contains(&"--format=custom".to_owned()));
        assert!(calls[0].windows(2).any(|w| w == ["-n", "identity"]));
        assert!(calls[1].contains(&"--single-transaction".to_owned()));
        assert!(calls[1].contains(&"--exit-on-error".to_owned()));
    }
}
