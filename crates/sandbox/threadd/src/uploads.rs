//! Files attached to a message (TC6, ADR-0052 amendment, `attachments_v1`).
//!
//! Before the driver sees a `send`, threadd downloads each attached file from the core with the
//! guest's own agent token and puts it at `<workdir>/.harness/uploads/<file_id>/<name>`. The bytes
//! never cross the driver's 1 MiB line; the driver receives only the absolute path. A name from a
//! person is never trusted as a path: [`sanitize_name`] keeps one plain file name.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use futures_util::StreamExt;
use reqwest::header::{self, HeaderValue};
use secrecy::ExposeSecret;
use tokio::io::AsyncWriteExt;

use crate::{agent, credentials};

/// The capability threadd announces in its `hello`: it downloads message attachments into the
/// workspace and hands the driver their paths.
pub const CAPABILITY: &str = "attachments_v1";

/// The largest file threadd accepts (the same cap as the core's upload policy).
pub const MAX_BYTES: u64 = 25 * 1024 * 1024;

/// The longest file name, in bytes.
const MAX_NAME_BYTES: usize = 255;

/// A file name that is safe to create under the upload directory: the last path component
/// (`\` counts as `/`), no control characters, no leading dots, not empty, `.` or `..`, at most
/// 255 bytes. Falls back to `file`.
#[must_use]
pub fn sanitize_name(raw: &str) -> String {
    let normalized = raw.replace('\\', "/");
    let last = normalized.rsplit('/').next().unwrap_or("");
    let cleaned: String = last.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim_start_matches('.').trim();
    let mut end = trimmed.len().min(MAX_NAME_BYTES);
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let name = trimmed[..end].trim_end();
    if name.is_empty() {
        "file".to_owned()
    } else {
        name.to_owned()
    }
}

/// Why a download failed. The text is for the log only and never reaches the person.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error("{0}")]
    Refused(&'static str),
    #[error("the core answered {0}")]
    Status(u16),
    #[error("filesystem: {0}")]
    Io(#[from] std::io::Error),
}

/// Downloads message attachments for the driver handle.
#[derive(Clone)]
pub(crate) struct Downloader {
    agent: agent::Handle,
    workdir: PathBuf,
    environment: PathBuf,
    client: Option<reqwest::Client>,
    max_bytes: u64,
    refresh_timeout: Duration,
    /// How long a download waits for the agent token after a binding.
    token_timeout: Duration,
}

impl Downloader {
    pub(crate) fn new(agent: agent::Handle, workdir: PathBuf, environment: PathBuf) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(600))
            .user_agent("wrapt-threadd")
            .build()
            .ok();
        Self {
            agent,
            workdir,
            environment,
            client,
            max_bytes: MAX_BYTES,
            refresh_timeout: Duration::from_secs(10),
            token_timeout: Duration::from_secs(30),
        }
    }

    /// Download one file; the absolute path it landed at.
    pub(crate) async fn download(&self, file_id: &str, name: &str) -> Result<PathBuf, Failure> {
        let file_id = uuid::Uuid::parse_str(file_id)
            .map_err(|_| Failure::Refused("file id is not a UUID"))?
            .to_string();
        let client = self
            .client
            .as_ref()
            .ok_or(Failure::Refused("HTTP client unavailable"))?;
        let sandbox = self
            .agent
            .binding()
            .and_then(|b| sandbox_header(&b.fields.sandbox))
            .ok_or(Failure::Refused("no sandbox binding"))?;
        // The token first: right after a binding it may still be on its way.
        let credentials = self.agent.credentials();
        let token = credentials
            .token_within(self.token_timeout)
            .await
            .ok_or(Failure::Refused("no agent token"))?;
        let base = self.base_url().await?;
        let url = base
            .join(&format!(
                "api/internal/sandbox/{}/files/{file_id}",
                sandbox.to_str().unwrap_or_default()
            ))
            .map_err(|_| Failure::Refused("invalid WRAPT_URL"))?;
        let mut response = fetch(client, &url, &token, &sandbox).await?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            drop(response);
            let renewed = credentials
                .refresh_after_401(&token, self.refresh_timeout)
                .await
                .ok_or(Failure::Refused("token refresh failed"))?;
            response = fetch(client, &url, &renewed, &sandbox).await?;
        }
        if !response.status().is_success() {
            return Err(Failure::Status(response.status().as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|len| len > self.max_bytes)
        {
            return Err(Failure::Refused("file is too large"));
        }
        let dir = self.workdir.join(".harness").join("uploads").join(&file_id);
        create_dirs(&self.workdir, &dir)?;
        let target = dir.join(sanitize_name(name));
        let partial = dir.join(format!(".{file_id}.part"));
        let written = stream_to(&partial, response, self.max_bytes).await;
        if let Err(error) = written {
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(error);
        }
        if let Err(error) = tokio::fs::rename(&partial, &target).await {
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(error.into());
        }
        Ok(target)
    }

    /// `WRAPT_URL` from the agent environment file, the way `mcp_forward` reads
    /// `WRAPT_MCP_URL`; re-read on every call.
    async fn base_url(&self) -> Result<reqwest::Url, Failure> {
        let text = tokio::fs::read_to_string(&self.environment).await?;
        let mut url = text
            .lines()
            .filter_map(|l| l.split_once('='))
            .filter(|(key, _)| *key == "WRAPT_URL")
            .map(|(_, value)| value)
            .next_back()
            .and_then(credentials::valid_url)
            .ok_or(Failure::Refused("WRAPT_URL unavailable"))?;
        url.set_query(None);
        url.set_fragment(None);
        if !url.path().ends_with('/') {
            let path = format!("{}/", url.path());
            url.set_path(&path);
        }
        Ok(url)
    }
}

async fn fetch(
    client: &reqwest::Client,
    url: &reqwest::Url,
    token: &secrecy::SecretString,
    sandbox: &HeaderValue,
) -> Result<reqwest::Response, Failure> {
    let mut auth = HeaderValue::from_str(&format!("Bearer {}", token.expose_secret()))
        .map_err(|_| Failure::Refused("invalid agent token"))?;
    auth.set_sensitive(true);
    client
        .get(url.clone())
        .header(header::AUTHORIZATION, auth)
        .header("x-wrapt-sandbox", sandbox.clone())
        .send()
        .await
        .map_err(|_| Failure::Refused("the core could not be reached"))
}

async fn stream_to(
    path: &Path,
    response: reqwest::Response,
    max_bytes: u64,
) -> Result<(), Failure> {
    // threadd runs as root in a workspace the agent can write: a leftover partial file, or a
    // symlink the agent planted in its place, is removed (never followed), and the new file is
    // created exclusively, which refuses a symlink that appears in between.
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    owned_by_dev(path)?;
    let mut total = 0_u64;
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| Failure::Refused("the download was interrupted"))?;
        total += chunk.len() as u64;
        if total > max_bytes {
            return Err(Failure::Refused("file is too large"));
        }
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    Ok(())
}

/// Create `<workdir>/.harness/uploads/<id>` owned by the agent user (threadd runs as root in the
/// guest; the agent must be able to read and clean up what it was sent). A component that exists
/// must be a real directory: a symlink the agent planted is refused, never followed.
fn create_dirs(workdir: &Path, dir: &Path) -> Result<(), Failure> {
    std::fs::create_dir_all(workdir)?;
    let mut current = workdir.to_owned();
    for part in dir.strip_prefix(workdir).unwrap_or(dir).components() {
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                return Err(Failure::Refused(
                    "the upload directory is not a plain directory",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current)?;
                owned_by_dev(&current)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn owned_by_dev(path: &Path) -> std::io::Result<()> {
    if let Some((uid, gid)) = crate::socket::dev_owner()? {
        std::os::unix::fs::chown(path, Some(uid), Some(gid))?;
    }
    Ok(())
}

/// A sandbox key as a header value: 1-128 visible ASCII characters.
fn sandbox_header(key: &str) -> Option<HeaderValue> {
    (!key.is_empty() && key.len() <= 128 && key.bytes().all(|b| b.is_ascii_graphic()))
        .then(|| HeaderValue::from_str(key).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::sanitize_name;

    #[test]
    fn a_path_in_a_name_is_reduced_to_its_last_component() {
        for (raw, want) in [
            ("../../etc/passwd", "passwd"),
            ("..\\x", "x"),
            ("C:\\Users\\a\\report.pdf", "report.pdf"),
            ("a/b/c.txt", "c.txt"),
            ("/abs/olute.txt", "olute.txt"),
            (".hidden", "hidden"),
            ("...dots.txt", "dots.txt"),
            ("plain name.png", "plain name.png"),
        ] {
            assert_eq!(sanitize_name(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn an_unusable_name_becomes_file() {
        for raw in ["", ".", "..", "...", "a/", "../", "\\", "\u{0}\n\t", "  "] {
            assert_eq!(sanitize_name(raw), "file", "{raw:?}");
        }
    }

    #[test]
    fn a_planted_symlink_in_the_upload_path_is_refused_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let workdir = root.path().join("workspace");
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir_all(workdir.join(".harness")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, workdir.join(".harness").join("uploads")).unwrap();
        let dir = workdir.join(".harness").join("uploads").join("id");
        assert!(super::create_dirs(&workdir, &dir).is_err());
        assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn a_planted_symlink_at_the_partial_file_is_replaced_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let victim = root.path().join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        let partial = root.path().join(".id.part");
        std::os::unix::fs::symlink(&victim, &partial).unwrap();
        let server = axum_body(b"new bytes").await;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let response = reqwest::get(&server).await.unwrap();
        super::stream_to(&partial, response, 1024).await.unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(
            !std::fs::symlink_metadata(&partial)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&partial).unwrap(), b"new bytes");
    }

    /// A one-route loopback server answering `body`; its URL.
    async fn axum_body(body: &'static [u8]) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route("/", axum::routing::get(move || async move { body }));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}/")
    }

    #[test]
    fn control_characters_are_removed_and_the_length_is_capped() {
        assert_eq!(sanitize_name("a\u{0}b\nc\u{7f}d.txt"), "abcd.txt");
        let long = format!("{}.txt", "é".repeat(300));
        let name = sanitize_name(&long);
        assert!(name.len() <= 255, "{}", name.len());
        assert!(name.starts_with('é'));
        assert!(!name.contains('/') && !name.is_empty());
    }
}
