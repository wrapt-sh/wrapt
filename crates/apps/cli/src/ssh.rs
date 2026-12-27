//! SSH identities and the binary console-gateway transport (ADR-0053, AG4 D13).
//!
//! `ssh-refresh` runs from `Match exec`, while OpenSSH reads its configuration. Renewal in
//! `ssh-proxy` would be too late: OpenSSH loads the certificate before starting ProxyCommand.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::Method;
use rustls_platform_verifier::BuilderVerifierExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use ssh_key::private::Ed25519Keypair;
use ssh_key::{Certificate, LineEnding, PrivateKey};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{Connector, connect_async_tls_with_config};
use url::Url;
use wrapt_console_api::TicketKind;
use wrapt_console_api::dto::{
    ConsoleTicketRequest, ConsoleTicketResponse, SshCertRequest, SshCertResponse,
};
use wrapt_core::time::{Clock, SystemClock};

use crate::cli::Thread;
use crate::config::{self, Env, Server};
use crate::exit::CliError;
use crate::http::{Client, problem_error};
use crate::{Io, TokenStore};

const RENEW_BEFORE: u64 = 120;

/// Canonical thread keys are also safe path components and shell arguments.
fn thread_key(key: &str) -> Result<String, CliError> {
    let key = key.to_ascii_uppercase();
    let valid = key.strip_prefix("TH-").is_some_and(|number| {
        !number.is_empty() && !number.starts_with('0') && number.bytes().all(|b| b.is_ascii_digit())
    });
    if !valid {
        return Err(CliError::usage(
            "the thread key must be TH-<positive number>",
        ));
    }
    Ok(key)
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Builds the exact `ssh` argv. Only ProxyCommand crosses a shell boundary, inside OpenSSH.
///
/// # Errors
/// Invalid thread key or a non-UTF-8 executable path that cannot be quoted for the shell.
pub fn ssh_args(
    executable: &Path,
    server: &Server,
    key: &str,
    identity: &Path,
    certificate: &Path,
) -> Result<Vec<OsString>, CliError> {
    let key = thread_key(key)?;
    let executable = executable
        .to_str()
        .ok_or_else(|| CliError::failure("the wrapt executable path is not UTF-8"))?;
    let mut cert_option = OsString::from("CertificateFile=");
    cert_option.push(certificate);
    Ok(vec![
        "-i".into(),
        identity.as_os_str().to_owned(),
        "-o".into(),
        cert_option,
        "-o".into(),
        "IdentitiesOnly=yes".into(),
        "-o".into(),
        format!(
            "ProxyCommand={} --server {} thread ssh-proxy {key}",
            shell_quote(executable),
            shell_quote(&server.origin)
        )
        .into(),
        "-o".into(),
        "StrictHostKeyChecking=no".into(),
        "-o".into(),
        "UserKnownHostsFile=/dev/null".into(),
        "-o".into(),
        "ForwardAgent=no".into(),
        format!("dev@{}", key.to_ascii_lowercase()).into(),
    ])
}

struct Identity {
    /// The directory the SSH configuration names: the first of `wrapt`, `workplace` and `harness`
    /// under the config home that already holds this thread's identity, else `wrapt` (a new
    /// installation). Files an existing `~/.ssh/config` points at are never moved (ADR-0124).
    directory: PathBuf,
    key: PathBuf,
    certificate: PathBuf,
    default_directory: bool,
    /// The config-directory name of `directory` (`wrapt`, `workplace` or `harness`).
    name: &'static str,
    /// Other older directories that also hold this thread's identity: SSH configs written
    /// before the renames point there, so they are renewed too (ADR-0113, ADR-0124).
    legacy: Vec<PathBuf>,
}

/// The config directories, newest first (ADR-0124; the older two are removed in WR3).
const CONFIG_NAMES: [&str; 3] = ["wrapt", "workplace", "harness"]; // legacy (ADR-0124): removed in WR3

impl Identity {
    fn new(env: &Env, key: &str) -> Result<Self, CliError> {
        let default = env.var("HOME").map(|home| Path::new(home).join(".config"));
        let config = env
            .var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| default.clone())
            .ok_or_else(|| {
                CliError::failure("HOME or XDG_CONFIG_HOME is required for SSH identities")
            })?;
        let default_directory = default.as_ref() == Some(&config);
        let base = if config.is_absolute() {
            config
        } else {
            std::env::current_dir().map_err(file_error)?.join(config)
        };
        let alias = key.to_ascii_lowercase();
        let holders: Vec<(&'static str, PathBuf)> = CONFIG_NAMES
            .iter()
            .map(|name| (*name, base.join(name).join("ssh")))
            .filter(|(_, dir)| {
                dir.join(&alias).exists() || dir.join(format!("{alias}-cert.pub")).exists()
            })
            .collect();
        let (name, directory) = holders
            .first()
            .cloned()
            .unwrap_or_else(|| (CONFIG_NAMES[0], base.join(CONFIG_NAMES[0]).join("ssh")));
        let legacy = holders
            .into_iter()
            .skip(1)
            .map(|(_, directory)| directory)
            .collect();
        Ok(Self {
            key: directory.join(&alias),
            certificate: directory.join(format!("{alias}-cert.pub")),
            directory,
            default_directory,
            name,
            legacy,
        })
    }

    fn fresh(&self) -> bool {
        let Some(private) = fs::read(&self.key)
            .ok()
            .and_then(|bytes| PrivateKey::from_openssh(bytes).ok())
        else {
            return false;
        };
        let Some(cert) = fs::read_to_string(&self.certificate)
            .ok()
            .and_then(|text| Certificate::from_openssh(&text).ok())
        else {
            return false;
        };
        let Ok(now) = u64::try_from(SystemClock.now().as_jiff().as_second()) else {
            return false;
        };
        cert.public_key() == private.public_key().key_data()
            && cert.valid_after() <= now
            && cert.valid_before() >= now.saturating_add(RENEW_BEFORE)
    }

    async fn renew(&self, client: &Client, key: &str) -> Result<(), CliError> {
        let mut seed = [0; 32];
        getrandom::fill(&mut seed)
            .map_err(|e| CliError::failure(format!("no source of randomness: {e}")))?;
        let private = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
        let request = SshCertRequest {
            public_key: private.public_key().to_openssh().map_err(key_error)?,
        };
        let response: SshCertResponse =
            post(client, &format!("/api/v1/threads/{key}/ssh-cert"), &request).await?;
        let cert = Certificate::from_openssh(&response.certificate).map_err(key_error)?;
        if cert.public_key() != private.public_key().key_data() {
            return Err(CliError::failure(
                "the SSH certificate does not belong to the generated key",
            ));
        }
        let encoded = private.to_openssh(LineEnding::LF).map_err(key_error)?;
        private_directory(&self.directory)?;
        // Stage both files before replacing either. An API failure leaves the old pair intact.
        let staged_key = StagedFile::write(&self.directory, encoded.as_bytes())?;
        let staged_cert = StagedFile::write(&self.directory, response.certificate.as_bytes())?;
        fs::rename(&staged_key.path, &self.key).map_err(file_error)?;
        fs::rename(&staged_cert.path, &self.certificate).map_err(file_error)?;
        for legacy in &self.legacy {
            let alias = key.to_ascii_lowercase();
            private_directory(legacy)?;
            let staged_key = StagedFile::write(legacy, encoded.as_bytes())?;
            let staged_cert = StagedFile::write(legacy, response.certificate.as_bytes())?;
            fs::rename(&staged_key.path, legacy.join(&alias)).map_err(file_error)?;
            fs::rename(&staged_cert.path, legacy.join(format!("{alias}-cert.pub")))
                .map_err(file_error)?;
        }
        Ok(())
    }

    fn config(&self, key: &str, server: &Server) -> Result<String, CliError> {
        let alias = key.to_ascii_lowercase();
        let directory = if self.default_directory {
            format!("~/.config/{}/ssh", self.name)
        } else {
            self.directory
                .to_str()
                .ok_or_else(|| CliError::failure("the SSH directory is not UTF-8"))?
                .to_owned()
        };
        let identity = config_path(&format!("{directory}/{alias}"));
        let certificate = config_path(&format!("{directory}/{alias}-cert.pub"));
        let server = shell_quote(&server.origin);
        Ok(format!(
            "Host {alias}\n  HostName {alias}\nMatch host {alias} exec \"wrapt --server {server} thread ssh-refresh {key}\"\n  User dev\n  IdentityFile {identity}\n  CertificateFile {certificate}\n  IdentitiesOnly yes\n  ProxyCommand wrapt --server {server} thread ssh-proxy {key}\n  StrictHostKeyChecking no\n  UserKnownHostsFile /dev/null\n  ForwardAgent no\n"
        ))
    }
}

fn config_path(path: &str) -> String {
    if path
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\\' | '#'))
    {
        format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        path.to_owned()
    }
}

fn file_error(error: impl std::fmt::Display) -> CliError {
    CliError::failure(format!("cannot access the SSH identity files: {error}"))
}

fn key_error(error: impl std::fmt::Display) -> CliError {
    CliError::failure(format!("cannot encode or read the SSH identity: {error}"))
}

fn private_directory(path: &Path) -> Result<(), CliError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(file_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(file_error)?;
    }
    Ok(())
}

/// A private temporary file in the destination directory, removed on every error path.
struct StagedFile {
    path: PathBuf,
}

impl StagedFile {
    fn write(directory: &Path, bytes: &[u8]) -> Result<Self, CliError> {
        let name = crate::idempotency_key()?;
        let path = directory.join(format!(".{name}.tmp"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path).map_err(file_error)?;
        let staged = Self { path };
        file.write_all(bytes).map_err(file_error)?;
        file.sync_all().map_err(file_error)?;
        Ok(staged)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn post<T: DeserializeOwned>(
    client: &Client,
    path: &str,
    body: &impl Serialize,
) -> Result<T, CliError> {
    let body = serde_json::to_value(body)
        .map_err(|e| CliError::failure(format!("cannot encode the request: {e}")))?;
    let value = client
        .api(
            &Method::POST,
            path,
            &[("Idempotency-Key".to_owned(), crate::idempotency_key()?)],
            Some(&body),
        )
        .await?;
    serde_json::from_value(value)
        .map_err(|e| CliError::failure(format!("cannot decode the answer: {e}")))
}

pub(crate) async fn execute(
    command: &Thread,
    env: &Env,
    io: &mut Io,
    store: &dyn TokenStore,
    server: Server,
) -> Result<(), CliError> {
    let raw_key = match command {
        Thread::Ssh(args) => &args.key,
        Thread::SshRefresh(args) | Thread::SshProxy(args) => &args.key,
    };
    let key = thread_key(raw_key)?;
    if matches!(command, Thread::SshProxy(_)) {
        let client = Client::new(server.clone(), config::resolve_token(env, store, &server)?)?
            .with_sandbox_from(env);
        return proxy(&client, &key, tokio::io::stdin(), tokio::io::stdout()).await;
    }
    let identity = Identity::new(env, &key)?;
    if matches!(command, Thread::SshRefresh(_)) && identity.fresh() {
        return Ok(());
    }
    let client = Client::new(server.clone(), config::resolve_token(env, store, &server)?)?
        .with_sandbox_from(env);
    identity.renew(&client, &key).await?;
    match command {
        Thread::Ssh(args) if args.print_config => io
            .out
            .write_all(identity.config(&key, &server)?.as_bytes())
            .map_err(file_error),
        Thread::Ssh(_) => {
            let executable = std::env::current_exe().map_err(file_error)?;
            let args = ssh_args(
                &executable,
                &server,
                &key,
                &identity.key,
                &identity.certificate,
            )?;
            exec_ssh(&args)
        }
        Thread::SshRefresh(_) | Thread::SshProxy(_) => Ok(()),
    }
}

fn exec_ssh(args: &[OsString]) -> Result<(), CliError> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = std::process::Command::new("ssh").args(args).exec();
        Err(CliError::failure(format!("cannot start ssh: {error}")))
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        Err(CliError::failure(
            "thread ssh requires Unix process execution",
        ))
    }
}

fn websocket_error(error: WsError) -> CliError {
    match error {
        WsError::Http(response) => problem_error(
            response.status().as_u16(),
            response
                .body()
                .as_deref()
                .and_then(|body| serde_json::from_slice(body).ok()),
        ),
        WsError::Io(error) => {
            CliError::network(format!("the SSH gateway connection failed: {error}"))
        }
        WsError::Protocol(error) => {
            CliError::network(format!("the SSH gateway protocol failed: {error}"))
        }
        // Do not include the URL: its query holds the single-use ticket.
        _ => CliError::network("the SSH gateway connection failed"),
    }
}

async fn proxy(
    client: &Client,
    key: &str,
    mut input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> Result<(), CliError> {
    let ticket: ConsoleTicketResponse = post(
        client,
        &format!("/api/v1/threads/{key}/console/ticket"),
        &ConsoleTicketRequest {
            kind: TicketKind::Ssh,
            ..Default::default()
        },
    )
    .await?;
    let mut url =
        Url::parse(&ticket.url).map_err(|_| CliError::failure("the SSH gateway URL is invalid"))?;
    if !matches!(url.scheme(), "ws" | "wss") {
        return Err(CliError::failure("the SSH gateway URL must use ws or wss"));
    }
    url.query_pairs_mut().append_pair("ticket", &ticket.ticket);
    let connector = if url.scheme() == "wss" {
        let tls = rustls::ClientConfig::builder()
            .with_platform_verifier()
            .map_err(|e| CliError::failure(format!("cannot configure gateway TLS: {e}")))?
            .with_no_client_auth();
        Some(Connector::Rustls(Arc::new(tls)))
    } else {
        None
    };
    // URL requests add neither Origin nor a WebSocket subprotocol or the core's bearer token.
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(20),
        connect_async_tls_with_config(url.as_str(), None, true, connector),
    )
    .await
    .map_err(|_| CliError::network("connecting to the SSH gateway timed out"))?
    .map_err(websocket_error)?;
    let mut bytes = vec![0; 32 * 1024];
    let mut eof = false;
    loop {
        tokio::select! {
            read = input.read(&mut bytes), if !eof => {
                let n = read.map_err(|e| CliError::failure(format!("cannot read SSH input: {e}")))?;
                if n == 0 {
                    eof = true;
                    socket.close(None).await.map_err(websocket_error)?;
                } else {
                    socket.send(Message::Binary(bytes[..n].to_vec().into())).await.map_err(websocket_error)?;
                }
            }
            message = socket.next() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    output.write_all(&bytes).await.map_err(|e| CliError::failure(format!("cannot write SSH output: {e}")))?;
                    output.flush().await.map_err(|e| CliError::failure(format!("cannot flush SSH output: {e}")))?;
                }
                Some(Ok(Message::Close(_))) | None => {
                    let _ = socket.flush().await;
                    return Ok(());
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {
                    // Tungstenite queues automatic pong replies; flush them without input.
                    socket.flush().await.map_err(websocket_error)?;
                }
                Some(Ok(_)) => return Err(CliError::failure("the SSH gateway sent a non-binary frame")),
                Some(Err(error)) => return Err(websocket_error(error)),
            },
        }
    }
}
