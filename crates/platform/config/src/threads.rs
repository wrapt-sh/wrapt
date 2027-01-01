//! `[threads]`: the static configuration of the Threads module (AG6a plan D19). The runtime
//! settings (`threads.enabled`, `threads.max_running`, ...) live in Postgres; these values come
//! from files and the git-ignored `.env` as `WRAPT__THREADS__*`.
//!
//! | Key | Env | What |
//! |---|---|---|
//! | `seat_key` | `WRAPT__THREADS__SEAT_KEY` | 32 random bytes, base64: encrypts the subscription-seat credentials at rest. Secret (`[redacted]` in `Debug` and the effective configuration). Absent: Threads cannot store a seat |
//! | `control_plane_accounts` | `WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS` | The **names** of the service accounts (`wrapt-server service-accounts create --name ...`) allowed to call the internal sandbox API, comma-separated in the environment. A service-account request carries only its token id, so the module resolves the name with `ServiceAccounts::name_of_token`. Empty: every internal route answers `403` |
//! | `repos` | `WRAPT__THREADS__REPOS` | The repositories a thread may work on, `owner/name`, comma-separated in the environment |
//! | `seat_probe.anthropic`, `seat_probe.openai` | `WRAPT__THREADS__SEAT_PROBE__ANTHROPIC`, `...__OPENAI` | Base URLs of the providers' endpoints the seat probe calls. Defaults are the providers' own; a test or a proxy overrides them. `https`, or `http` for a loopback host only |
//! | `seat_probe.chatgpt` | `WRAPT__THREADS__SEAT_PROBE__CHATGPT` | Base URL of ChatGPT's backend, where the probe checks a Codex login made with a ChatGPT account (`{base}/wham/usage`, ADR-0054 amendment 2026-12-09). Default `https://chatgpt.com/backend-api`. Same URL rule |
//! | `pairing.core_url` | `WRAPT__THREADS__PAIRING__CORE_URL` | The address a paired runner's control plane dials for the internal sandbox API (OV4b). `https`, or `http` for a loopback host only. Unset: pairing is unavailable |
//! | `pairing.thread_core_url` | `WRAPT__THREADS__PAIRING__THREAD_CORE_URL` | Where the machine's forward sends the threads' core calls. Default: `core_url`. Same URL rule |
//! | `pairing.thread_console_addr` | `WRAPT__THREADS__PAIRING__THREAD_CONSOLE_ADDR` | `host:port` of the console gateway's tunnel listener. Default: the host of `core_url`, port 8091 |
//! | `pairing.runner_binary_url`, `pairing.runner_binary_sha256` | `WRAPT__THREADS__PAIRING__RUNNER_BINARY_URL`, `...__RUNNER_BINARY_SHA256` | The `wrapt-sandbox` download and its SHA-256 for the installer command and the cloud-init block. Unset, a released Wrapt names its own release, whose files hold the program for every processor. `https`, or `http` for a loopback host only |
//! | `pairing.tunnel_ca_dir` | `WRAPT__THREADS__PAIRING__TUNNEL_CA_DIR` | A directory with `ca.pem` and `ca.key`, the console gateway's tunnel CA, from which Wrapt issues console identities for paired runners (OV4c D9, `POST /api/internal/sandbox/v1/tunnel-identities`). Read on each request; unset or unreadable answers `503 tunnel_unavailable`, and the paired runner then has no console |
//! | `link.direction` | `WRAPT__THREADS__LINK__DIRECTION` | Who dials a new pairing's link (OV4c): `auto` (default: `runner_dials` when `pairing.core_url` is set, else `wrapt_dials`), `wrapt_dials` or `runner_dials` |
//! | `link.console_addr` | `WRAPT__THREADS__LINK__CONSOLE_ADDR` | `host:port` of the console gateway's tunnel listener as Wrapt reaches it for a paired runner's link. Default `127.0.0.1:8091` |
//! | `pairing.thread_image` | `WRAPT__THREADS__PAIRING__THREAD_IMAGE` | The digest-pinned thread image reference the installer pulls (`REF@sha256:...`) |
//! | `pairing.runner_image` | `WRAPT__THREADS__PAIRING__RUNNER_IMAGE` | The digest-pinned image that holds `wrapt-sandbox`, for the Kubernetes runner (OV4d). Unset: the Kubernetes choice is unavailable |
//! | `cloud.aws_installer_url` | `WRAPT__THREADS__CLOUD__AWS_INSTALLER_URL` | The operator's S3 copy of `/runner/install.sh` (OV4d2). Same checks as the template URL. Needed for AWS only when Wrapt has no stable address |
//! | `cloud.aws_template_url` | `WRAPT__THREADS__CLOUD__AWS_TEMPLATE_URL` | The operator's S3 copy of the runner's CloudFormation template (OV4d). `https`, an S3 host on `amazonaws.com`. Unset: the AWS choice is unavailable |
//! | `cloud.aws_instance_types` | `WRAPT__THREADS__CLOUD__AWS_INSTANCE_TYPES` | Optional allow-list of AWS instance types shown in the dialog, comma-separated in the environment |

use std::fmt;

use garde::Validate;
use serde::{Deserialize, Deserializer, Serialize};

use crate::Secret;

/// The default base URL of the Anthropic API.
pub const DEFAULT_ANTHROPIC_PROBE: &str = "https://api.anthropic.com";
/// The default base URL of the OpenAI API.
pub const DEFAULT_OPENAI_PROBE: &str = "https://api.openai.com";
/// The default base URL of ChatGPT's backend, as Codex names it (`chatgpt_base_url`).
pub const DEFAULT_CHATGPT_PROBE: &str = "https://chatgpt.com/backend-api";

/// `[threads]`.
#[derive(Debug, Default, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ThreadsConfig {
    /// The key that encrypts seat credentials at rest: 32 random bytes as base64 (standard or
    /// URL-safe alphabet, padding optional). Generate one with `openssl rand -base64 32`.
    #[serde(default, deserialize_with = "crate::empty_is_unset")]
    #[garde(custom(valid_seat_key))]
    pub seat_key: Option<Secret>,
    /// Names of the service accounts that may call the internal sandbox API (see the module
    /// documentation).
    #[serde(default, deserialize_with = "list")]
    #[garde(inner(custom(valid_account_name)))]
    pub control_plane_accounts: Vec<String>,
    /// The repositories threads may work on, `owner/name`.
    #[serde(default, deserialize_with = "list")]
    #[garde(inner(custom(valid_repo)))]
    pub repos: Vec<String>,
    /// `[threads.seat_probe]`.
    #[serde(default)]
    #[garde(dive)]
    pub seat_probe: SeatProbeConfig,
    /// `[threads.pairing]` (OV4b).
    #[serde(default)]
    #[garde(dive)]
    pub pairing: PairingConfig,
    /// `[threads.cloud]` (OV4d).
    #[serde(default)]
    #[garde(dive)]
    // Boxed so `AppConfig` stays small: clippy `large_futures` in test fixtures that hold it.
    pub cloud: Box<CloudConfig>,
    /// `[threads.link]` (OV4c).
    #[serde(default)]
    #[garde(dive)]
    pub link: LinkConfig,
}

impl ThreadsConfig {
    /// Whether the service account named `name` may call the internal sandbox API.
    #[must_use]
    pub fn is_control_plane(&self, name: &str) -> bool {
        self.control_plane_accounts.iter().any(|a| a == name)
    }

    /// The decoded seat key, if one is configured. Call sites should be few and deliberate.
    ///
    /// # Errors
    /// [`SeatKeyError`] when the configured value is not 32 bytes of base64 (loading refuses
    /// such a value, so this is for a configuration built in code).
    pub fn seat_key_bytes(&self) -> Result<Option<[u8; 32]>, SeatKeyError> {
        self.seat_key
            .as_ref()
            .map(|k| decode_key(k.expose()))
            .transpose()
    }
}

/// `[threads.seat_probe]`: where the seat probe calls.
#[derive(Debug, Clone, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SeatProbeConfig {
    /// The Anthropic API's base URL.
    #[serde(default = "default_anthropic")]
    #[garde(custom(valid_probe_url))]
    pub anthropic: String,
    /// The OpenAI API's base URL.
    #[serde(default = "default_openai")]
    #[garde(custom(valid_probe_url))]
    pub openai: String,
    /// ChatGPT's backend base URL, where a Codex ChatGPT login is checked (`{base}/wham/usage`).
    #[serde(default = "default_chatgpt")]
    #[garde(custom(valid_probe_url))]
    pub chatgpt: String,
}

fn default_anthropic() -> String {
    DEFAULT_ANTHROPIC_PROBE.to_owned()
}

fn default_openai() -> String {
    DEFAULT_OPENAI_PROBE.to_owned()
}

fn default_chatgpt() -> String {
    DEFAULT_CHATGPT_PROBE.to_owned()
}

impl Default for SeatProbeConfig {
    fn default() -> Self {
        Self {
            anthropic: default_anthropic(),
            openai: default_openai(),
            chatgpt: default_chatgpt(),
        }
    }
}

/// The default port of the console gateway's tunnel listener (ADR-0092).
pub const DEFAULT_CONSOLE_PORT: u16 = 8091;

/// `[threads.pairing]` (OV4b): what a paired runner needs to reach Wrapt and
/// what the installer downloads. Every URL is `https`, or `http` for a loopback host only: the
/// claim, status and every internal-API call of a paired runner rely on TLS for confidentiality
/// and replay protection.
#[derive(Debug, Clone, Default, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PairingConfig {
    /// The address a paired runner's control plane dials. Unset: pairing is unavailable.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_core_url)))]
    pub core_url: Option<String>,
    /// The URL the machine's forward sends threads' core calls to. Default: `core_url`.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_core_url)))]
    pub thread_core_url: Option<String>,
    /// `host:port` of the console gateway's tunnel listener. Default: `core_url`'s host and
    /// port 8091.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_host_port)))]
    pub thread_console_addr: Option<String>,
    /// The `wrapt-sandbox` download the installer takes. Unset: the files of this release.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_core_url)))]
    pub runner_binary_url: Option<String>,
    /// Its SHA-256, 64 hexadecimal characters.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_sha256)))]
    pub runner_binary_sha256: Option<String>,
    /// The digest-pinned thread image the installer pulls (`REF@sha256:<64 hex>`).
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_image)))]
    pub thread_image: Option<String>,
    /// The digest-pinned image that holds `wrapt-sandbox` (OV4d: the Kubernetes runner). Unset:
    /// the Kubernetes choice is unavailable.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_image)))]
    pub runner_image: Option<String>,
    /// A directory with `ca.pem` and `ca.key`: the console gateway's tunnel CA (OV4c). Only
    /// parsed here.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_dir_path)))]
    pub tunnel_ca_dir: Option<String>,
    /// The SHA-256 (64 hexadecimal characters) of the key the proxy in front of the sandbox
    /// listener sends in `X-Wrapt-Proxy-Key` on the runner paths.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_sha256)))]
    pub proxy_key_sha256: Option<String>,
    /// CIDRs whose (non-loopback) connections to the sandbox listener are the proxy.
    #[serde(default, deserialize_with = "list")]
    #[garde(custom(valid_proxy_peers))]
    pub proxy_peers: Vec<String>,
}

/// `[threads.cloud]` (OV4d, plan D8): what creating servers at a cloud provider needs beyond the
/// provider's own connection. Nothing is set by default.
#[derive(Debug, Clone, Default, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CloudConfig {
    /// The operator's S3 copy of the runner's CloudFormation template. Unset: AWS is unavailable.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_aws_template_url)))]
    pub aws_template_url: Option<String>,
    /// The operator's S3 copy of `/runner/install.sh`: where an AWS server downloads the installer
    /// when Wrapt has no public address (OV4d2). Unset: AWS is unavailable without one.
    #[serde(default, deserialize_with = "empty_text")]
    #[garde(inner(custom(valid_aws_template_url)))]
    pub aws_installer_url: Option<String>,
    /// An allow-list of AWS instance types for the dialog; empty: the template's own values.
    #[serde(default, deserialize_with = "list")]
    #[garde(inner(custom(valid_instance_type)))]
    pub aws_instance_types: Vec<String>,
}

/// Who dials the link of a new pairing (OV4c).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkDirectionSetting {
    /// `runner_dials` when `[threads.pairing] core_url` is set (Wrapt has a stable address),
    /// else `wrapt_dials`.
    #[default]
    Auto,
    /// Wrapt dials the runner's port.
    WraptDials,
    /// The runner dials Wrapt.
    RunnerDials,
}

/// The default `[threads.link] console_addr`.
pub const DEFAULT_LINK_CONSOLE_ADDR: &str = "127.0.0.1:8091";

/// `[threads.link]` (OV4c).
#[derive(Debug, Clone, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LinkConfig {
    /// Who dials a new pairing's link.
    #[serde(default)]
    #[garde(skip)]
    pub direction: LinkDirectionSetting,
    /// `host:port` of the console gateway's tunnel listener as Wrapt reaches it.
    #[serde(
        default = "default_console_addr",
        deserialize_with = "console_addr_text"
    )]
    #[garde(custom(valid_host_port))]
    pub console_addr: String,
}

fn default_console_addr() -> String {
    DEFAULT_LINK_CONSOLE_ADDR.to_owned()
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self {
            direction: LinkDirectionSetting::default(),
            console_addr: default_console_addr(),
        }
    }
}

/// An empty string is the default address.
fn console_addr_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(empty_text(deserializer)?.unwrap_or_else(default_console_addr))
}

fn valid_dir_path(value: &str, _ctx: &()) -> garde::Result {
    if value.contains('\0') || value.contains(char::is_control) {
        Err(garde::Error::new("must be a directory path"))
    } else {
        Ok(())
    }
}

/// Every entry is a CIDR with a prefix longer than zero: "every address" never names a proxy.
fn valid_proxy_peers(value: &[String], _ctx: &()) -> garde::Result {
    for entry in value {
        match entry.parse::<ipnet::IpNet>() {
            Ok(net) if net.prefix_len() > 0 => {}
            Ok(_) => {
                return Err(garde::Error::new(
                    "a proxy peer must not be 0.0.0.0/0 or ::/0 (every address)",
                ));
            }
            Err(_) => {
                return Err(garde::Error::new(
                    "a proxy peer must be a CIDR such as 10.0.0.0/24",
                ));
            }
        }
    }
    Ok(())
}

impl PairingConfig {
    /// The proxy key's SHA-256 as bytes (`None` when unset).
    #[must_use]
    pub fn proxy_key_sha256_bytes(&self) -> Option<[u8; 32]> {
        let hex = self.proxy_key_sha256.as_deref()?;
        let mut out = [0_u8; 32];
        if hex.len() != 64 {
            return None;
        }
        for (byte, pair) in out.iter_mut().zip(hex.as_bytes().chunks(2)) {
            let digits = std::str::from_utf8(pair).ok()?;
            *byte = u8::from_str_radix(digits, 16).ok()?;
        }
        Some(out)
    }

    /// The proxy peers as networks.
    #[must_use]
    pub fn proxy_peer_nets(&self) -> Vec<ipnet::IpNet> {
        self.proxy_peers
            .iter()
            .filter_map(|entry| entry.parse().ok())
            .collect()
    }

    /// `thread_core_url`, or `core_url` when it is not set.
    #[must_use]
    pub fn thread_core_url(&self) -> Option<&str> {
        self.thread_core_url.as_deref().or(self.core_url.as_deref())
    }

    /// `thread_console_addr`, or the host of `core_url` with port 8091.
    #[must_use]
    pub fn thread_console_addr(&self) -> Option<String> {
        if let Some(addr) = &self.thread_console_addr {
            return Some(addr.clone());
        }
        let host = url_host(self.core_url.as_deref()?)?;
        Some(if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{DEFAULT_CONSOLE_PORT}")
        } else {
            format!("{host}:{DEFAULT_CONSOLE_PORT}")
        })
    }
}

/// An empty string is the same as an unset key (an empty environment variable).
fn empty_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty()))
}

/// The host of an `http(s)` URL, brackets kept for an IPv6 literal.
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = if authority.starts_with('[') {
        authority.split_once(']').map(|(h, _)| format!("{h}]"))?
    } else {
        authority.split(':').next()?.to_owned()
    };
    (!host.is_empty()).then_some(host)
}

fn valid_core_url(value: &str, _ctx: &()) -> garde::Result {
    valid_probe_url(value, &()).map_err(|e| {
        if e.to_string().contains("loopback") {
            garde::Error::new(
                "must be an https URL; http is for a loopback host only (the paired runner's \
                 credentials and replay protection rely on TLS)",
            )
        } else {
            e
        }
    })
}

/// An `https` URL on an S3 host of `amazonaws.com` with a path: what CloudFormation's quick-create
/// link accepts as a `templateURL`.
fn valid_aws_template_url(value: &str, _ctx: &()) -> garde::Result {
    let ok = value.strip_prefix("https://").is_some_and(|rest| {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = authority.to_ascii_lowercase();
        !path.is_empty()
            && !value.contains(char::is_whitespace)
            && !authority.contains(['@', ':'])
            && host.ends_with(".amazonaws.com")
            && host.split('.').any(|label| label.starts_with("s3"))
    });
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be an https URL of an S3 object (https://BUCKET.s3.REGION.amazonaws.com/KEY)",
        ))
    }
}

fn valid_instance_type(value: &str, _ctx: &()) -> garde::Result {
    let ok = !value.is_empty()
        && value.len() <= 32
        && value.split_once('.').is_some_and(|(family, size)| {
            !family.is_empty()
                && !size.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be an instance type such as t3.large",
        ))
    }
}

fn valid_host_port(value: &str, _ctx: &()) -> garde::Result {
    let ok = value.rsplit_once(':').is_some_and(|(host, port)| {
        !host.is_empty()
            && !host.contains(char::is_whitespace)
            && !host.contains('/')
            && port.parse::<u16>().is_ok_and(|p| p > 0)
    });
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new("must be host:port"))
    }
}

fn valid_sha256(value: &str, _ctx: &()) -> garde::Result {
    if value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(garde::Error::new("must be 64 hexadecimal characters"))
    }
}

fn valid_image(value: &str, _ctx: &()) -> garde::Result {
    let ok = value.rsplit_once("@sha256:").is_some_and(|(name, digest)| {
        !name.is_empty()
            && !name.contains(char::is_whitespace)
            && digest.len() == 64
            && digest.bytes().all(|b| b.is_ascii_hexdigit())
    });
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be a digest-pinned image reference (name@sha256:<64 hex digits>)",
        ))
    }
}

/// The seat key is not 32 bytes of base64.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeatKeyError;

impl fmt::Display for SeatKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the seat key must be 32 bytes, base64-encoded")
    }
}

impl std::error::Error for SeatKeyError {}

/// A list as a TOML array, or as one comma-separated string (what an environment variable gives).
fn list<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        List(Vec<String>),
        Text(String),
    }
    Ok(match Either::deserialize(deserializer)? {
        Either::List(items) => items,
        Either::Text(text) => text
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    })
}

/// Standard or URL-safe base64, padded or not, to exactly 32 bytes.
fn decode_key(text: &str) -> Result<[u8; 32], SeatKeyError> {
    let mut bits: u32 = 0;
    let mut have: u32 = 0;
    let mut out = Vec::with_capacity(32);
    let trimmed = text.trim().trim_end_matches('=');
    for c in trimmed.chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' | '-' => 62,
            '/' | '_' => 63,
            _ => return Err(SeatKeyError),
        };
        bits = (bits << 6) | v;
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push(u8::try_from((bits >> have) & 0xff).map_err(|_| SeatKeyError)?);
            bits &= (1 << have) - 1;
        }
    }
    // 43 characters carry 258 bits: the 2 left over must be zero for a canonical encoding.
    if bits != 0 {
        return Err(SeatKeyError);
    }
    <[u8; 32]>::try_from(out).map_err(|_| SeatKeyError)
}

fn valid_seat_key(value: &Option<Secret>, _ctx: &()) -> garde::Result {
    match value {
        Some(key) if decode_key(key.expose()).is_err() => Err(garde::Error::new(
            "must be 32 random bytes, base64-encoded (openssl rand -base64 32)",
        )),
        _ => Ok(()),
    }
}

fn valid_account_name(value: &str, _ctx: &()) -> garde::Result {
    let ok = !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= 100
        && !value.chars().any(char::is_control);
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be a service account name: 1 to 100 characters, no surrounding spaces",
        ))
    }
}

fn valid_repo(value: &str, _ctx: &()) -> garde::Result {
    let part = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    match value.split_once('/') {
        Some((owner, name)) if part(owner) && part(name) => Ok(()),
        _ => Err(garde::Error::new("must be owner/name")),
    }
}

fn valid_probe_url(value: &str, _ctx: &()) -> garde::Result {
    let (scheme, rest) = value
        .split_once("://")
        .ok_or_else(|| garde::Error::new("must be an http(s) URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.contains(char::is_whitespace) {
        return Err(garde::Error::new(
            "must name a host, without credentials or spaces",
        ));
    }
    let host = authority
        .rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(authority, |(host, _)| host);
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    match scheme {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        "http" => Err(garde::Error::new(
            "http is for a loopback host only; the probe sends a seat credential",
        )),
        _ => Err(garde::Error::new("must be an http(s) URL")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigError, Loader};

    #[derive(Debug, Deserialize, Serialize, Validate)]
    #[serde(deny_unknown_fields)]
    struct Root {
        #[serde(default)]
        #[garde(dive)]
        threads: ThreadsConfig,
    }

    // 32 bytes of 0x07, as standard base64 (fictional test key, not a secret).
    const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";

    fn load(files: &str, vars: &[(&str, &str)]) -> Result<Root, ConfigError> {
        let dir = std::env::temp_dir().join(format!("wrapt-config-threads-{}", uuid_like()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("default.toml"), files).unwrap();
        let out = Loader::new()
            .dir(&dir)
            .environment(vars.iter().copied())
            .load();
        std::fs::remove_dir_all(&dir).unwrap();
        out
    }

    fn uuid_like() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        format!(
            "{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        )
    }

    #[test]
    fn an_empty_seat_key_is_the_same_as_an_absent_one() {
        let cfg = load("", &[("WRAPT__THREADS__SEAT_KEY", "")])
            .unwrap()
            .threads;
        assert!(cfg.seat_key.is_none());
        assert_eq!(cfg.seat_key_bytes().unwrap(), None);
    }

    #[test]
    fn absent_means_defaults_and_no_seat_key() {
        let cfg = load("", &[]).unwrap().threads;
        assert!(cfg.seat_key.is_none());
        assert!(cfg.control_plane_accounts.is_empty());
        assert!(cfg.repos.is_empty());
        assert_eq!(cfg.seat_probe.anthropic, "https://api.anthropic.com");
        assert_eq!(cfg.seat_probe.openai, "https://api.openai.com");
        assert_eq!(cfg.seat_probe.chatgpt, "https://chatgpt.com/backend-api");
        assert_eq!(cfg.seat_key_bytes().unwrap(), None);
        assert!(!cfg.is_control_plane("anyone"));
    }

    #[test]
    fn the_environment_sets_every_key_and_lists_are_comma_separated() {
        let cfg = load(
            "",
            &[
                ("WRAPT__THREADS__SEAT_KEY", KEY),
                (
                    "WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS",
                    "threads-control, threads-backup",
                ),
                ("WRAPT__THREADS__REPOS", "acme/widgets,acme/gadgets.example"),
                (
                    "WRAPT__THREADS__SEAT_PROBE__ANTHROPIC",
                    "http://127.0.0.1:9100",
                ),
                (
                    "WRAPT__THREADS__SEAT_PROBE__OPENAI",
                    "https://openai-proxy.example",
                ),
                (
                    "WRAPT__THREADS__SEAT_PROBE__CHATGPT",
                    "http://127.0.0.1:9101/backend-api",
                ),
            ],
        )
        .unwrap()
        .threads;
        assert_eq!(cfg.seat_key_bytes().unwrap(), Some([7u8; 32]));
        assert_eq!(
            cfg.control_plane_accounts,
            ["threads-control", "threads-backup"]
        );
        assert!(cfg.is_control_plane("threads-backup"));
        assert!(!cfg.is_control_plane("egress-tier"));
        assert_eq!(cfg.repos, ["acme/widgets", "acme/gadgets.example"]);
        assert_eq!(cfg.seat_probe.anthropic, "http://127.0.0.1:9100");
        assert_eq!(cfg.seat_probe.openai, "https://openai-proxy.example");
        assert_eq!(cfg.seat_probe.chatgpt, "http://127.0.0.1:9101/backend-api");
    }

    #[test]
    fn a_file_may_use_arrays() {
        let cfg = load(
            "[threads]\ncontrol_plane_accounts = [\"threads-control\"]\nrepos = [\"acme/widgets\"]\n",
            &[],
        )
        .unwrap()
        .threads;
        assert_eq!(cfg.control_plane_accounts, ["threads-control"]);
        assert_eq!(cfg.repos, ["acme/widgets"]);
    }

    #[test]
    fn the_seat_key_is_redacted_in_debug_and_the_effective_configuration() {
        let root = load("", &[("WRAPT__THREADS__SEAT_KEY", KEY)]).unwrap();
        let debug = format!("{root:?}");
        assert!(!debug.contains(KEY) && !debug.contains("BwcH"), "{debug}");
        assert!(debug.contains("[redacted]"));
        let effective = crate::effective_config(&root).to_string();
        assert!(!effective.contains(KEY) && effective.contains("[redacted]"));
    }

    #[test]
    fn a_bad_seat_key_is_refused_and_the_message_does_not_quote_it() {
        for bad in [
            "short",
            "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH",
            "not base64 at all !!!!!!!!!!!!!!!!!!!!!!!!!!!",
            // 33 bytes
            "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH",
        ] {
            let err = load("", &[("WRAPT__THREADS__SEAT_KEY", bad)]).unwrap_err();
            let ConfigError::Validation { fields } = &err else {
                panic!("expected a validation error, got {err:?}");
            };
            assert!(fields.iter().any(|f| f.contains("seat_key")), "{fields:?}");
            assert!(!err.to_string().contains(bad), "{err}");
        }
        // Without padding and URL-safe also decode.
        let cfg = load(
            "",
            &[(
                "WRAPT__THREADS__SEAT_KEY",
                "_-_-_-_-_-_-_-_-_-_-_-_-_-_-_-_-_-_-_-_-_-8",
            )],
        )
        .unwrap()
        .threads;
        assert!(cfg.seat_key_bytes().unwrap().is_some());
    }

    #[test]
    fn repos_accounts_and_probe_urls_are_checked() {
        for (key, value) in [
            ("WRAPT__THREADS__REPOS", "acme"),
            ("WRAPT__THREADS__REPOS", "acme/widgets/extra"),
            ("WRAPT__THREADS__REPOS", "acme/wid gets"),
            ("WRAPT__THREADS__SEAT_PROBE__ANTHROPIC", "ftp://x.example"),
            (
                "WRAPT__THREADS__SEAT_PROBE__ANTHROPIC",
                "http://api.example",
            ),
            (
                "WRAPT__THREADS__SEAT_PROBE__OPENAI",
                "https://user:pw@api.example",
            ),
            ("WRAPT__THREADS__SEAT_PROBE__OPENAI", "api.example"),
            (
                "WRAPT__THREADS__SEAT_PROBE__CHATGPT",
                "http://chatgpt.example/backend-api",
            ),
            (
                "WRAPT__THREADS__SEAT_PROBE__CHATGPT",
                "https://user:pw@chatgpt.example/backend-api",
            ),
        ] {
            assert!(
                matches!(
                    load("", &[(key, value)]),
                    Err(ConfigError::Validation { .. })
                ),
                "{key}={value}"
            );
        }
    }

    #[test]
    fn unknown_keys_are_refused() {
        assert!(load("[threads]\nseat_kee = \"x\"\n", &[]).is_err());
        assert!(
            load(
                "[threads.seat_probe]\nopenia = \"https://x.example\"\n",
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn pairing_is_unset_by_default_and_derives_its_forward_targets() {
        let cfg = load("", &[]).unwrap().threads.pairing;
        assert!(cfg.core_url.is_none() && cfg.thread_core_url().is_none());
        assert!(cfg.thread_console_addr().is_none());
        let cfg = load(
            "",
            &[
                ("WRAPT__THREADS__PAIRING__CORE_URL", "https://wrapt.example"),
                ("WRAPT__THREADS__PAIRING__RUNNER_BINARY_URL", ""),
            ],
        )
        .unwrap()
        .threads
        .pairing;
        assert_eq!(cfg.thread_core_url(), Some("https://wrapt.example"));
        assert_eq!(
            cfg.thread_console_addr().as_deref(),
            Some("wrapt.example:8091")
        );
        assert!(cfg.runner_binary_url.is_none());
        let cfg = load(
            "",
            &[
                (
                    "WRAPT__THREADS__PAIRING__CORE_URL",
                    "https://wrapt.example:8443",
                ),
                (
                    "WRAPT__THREADS__PAIRING__THREAD_CORE_URL",
                    "https://threads.example",
                ),
                (
                    "WRAPT__THREADS__PAIRING__THREAD_CONSOLE_ADDR",
                    "console.example:9000",
                ),
            ],
        )
        .unwrap()
        .threads
        .pairing;
        assert_eq!(cfg.thread_core_url(), Some("https://threads.example"));
        assert_eq!(
            cfg.thread_console_addr().as_deref(),
            Some("console.example:9000")
        );
    }

    #[test]
    fn pairing_refuses_http_off_loopback_and_accepts_it_on_loopback() {
        for key in [
            "WRAPT__THREADS__PAIRING__CORE_URL",
            "WRAPT__THREADS__PAIRING__THREAD_CORE_URL",
            "WRAPT__THREADS__PAIRING__RUNNER_BINARY_URL",
        ] {
            let err = load("", &[(key, "http://wrapt.example:8081")]).unwrap_err();
            let ConfigError::Validation { fields } = &err else {
                panic!("expected a validation error, got {err:?}");
            };
            assert!(
                fields
                    .iter()
                    .any(|f| f.contains("pairing") && f.contains("https")),
                "{fields:?}"
            );
            assert!(load("", &[(key, "http://127.0.0.1:8081")]).is_ok(), "{key}");
            assert!(load("", &[(key, "https://wrapt.example")]).is_ok(), "{key}");
        }
    }

    #[test]
    fn link_defaults_to_auto_and_the_local_console() {
        let cfg = load("", &[]).unwrap().threads;
        assert_eq!(cfg.link.direction, LinkDirectionSetting::Auto);
        assert_eq!(cfg.link.console_addr, "127.0.0.1:8091");
        assert!(cfg.pairing.tunnel_ca_dir.is_none());
        let cfg = load(
            "",
            &[
                ("WRAPT__THREADS__LINK__DIRECTION", "wrapt_dials"),
                ("WRAPT__THREADS__LINK__CONSOLE_ADDR", "console.example:9000"),
                (
                    "WRAPT__THREADS__PAIRING__TUNNEL_CA_DIR",
                    "/etc/wrapt/tunnel-ca",
                ),
            ],
        )
        .unwrap()
        .threads;
        assert_eq!(cfg.link.direction, LinkDirectionSetting::WraptDials);
        assert_eq!(cfg.link.console_addr, "console.example:9000");
        assert_eq!(
            cfg.pairing.tunnel_ca_dir.as_deref(),
            Some("/etc/wrapt/tunnel-ca")
        );
        let cfg = load("[threads.link]\ndirection = \"runner_dials\"\n", &[])
            .unwrap()
            .threads;
        assert_eq!(cfg.link.direction, LinkDirectionSetting::RunnerDials);
        // Empty values are the defaults, as for the other keys.
        let cfg = load(
            "",
            &[
                ("WRAPT__THREADS__LINK__CONSOLE_ADDR", ""),
                ("WRAPT__THREADS__PAIRING__TUNNEL_CA_DIR", ""),
            ],
        )
        .unwrap()
        .threads;
        assert_eq!(cfg.link.console_addr, "127.0.0.1:8091");
        assert!(cfg.pairing.tunnel_ca_dir.is_none());
    }

    #[test]
    fn link_refuses_an_unknown_direction_a_bad_console_addr_and_unknown_keys() {
        assert!(load("", &[("WRAPT__THREADS__LINK__DIRECTION", "both")]).is_err());
        for bad in [
            "console.example",
            ":8091",
            "console.example:0",
            "a b:80",
            "x:70000",
        ] {
            assert!(
                matches!(
                    load("", &[("WRAPT__THREADS__LINK__CONSOLE_ADDR", bad)]),
                    Err(ConfigError::Validation { .. })
                ),
                "{bad}"
            );
        }
        assert!(load("[threads.link]\ndirectio = \"auto\"\n", &[]).is_err());
    }

    #[test]
    fn pairing_checks_the_installer_inputs() {
        let digest = "a".repeat(64);
        assert!(
            load(
                "",
                &[
                    (
                        "WRAPT__THREADS__PAIRING__RUNNER_BINARY_SHA256",
                        digest.as_str()
                    ),
                    (
                        "WRAPT__THREADS__PAIRING__THREAD_IMAGE",
                        format!("registry.example/wrapt/thread@sha256:{digest}").as_str()
                    ),
                ]
            )
            .is_ok()
        );
        for (key, value) in [
            ("WRAPT__THREADS__PAIRING__RUNNER_BINARY_SHA256", "abc"),
            (
                "WRAPT__THREADS__PAIRING__THREAD_IMAGE",
                "registry.example/thread:latest",
            ),
            (
                "WRAPT__THREADS__PAIRING__THREAD_CONSOLE_ADDR",
                "console.example",
            ),
        ] {
            assert!(
                matches!(
                    load("", &[(key, value)]),
                    Err(ConfigError::Validation { .. })
                ),
                "{key}={value}"
            );
        }
        assert!(load("[threads.pairing]\ncore_ur = \"https://x.example\"\n", &[]).is_err());
    }

    #[test]
    fn the_proxy_settings_are_empty_by_default_and_read_from_a_file_and_the_environment() {
        let cfg = load("", &[]).unwrap().threads.pairing;
        assert!(cfg.proxy_key_sha256.is_none() && cfg.proxy_peers.is_empty());
        assert_eq!(cfg.proxy_key_sha256_bytes(), None);
        assert!(cfg.proxy_peer_nets().is_empty());

        let digest = "ab".repeat(32);
        let toml = format!(
            "[threads.pairing]\nproxy_key_sha256 = \"{digest}\"\nproxy_peers = [\"10.0.0.0/24\", \"192.0.2.10/32\"]\n"
        );
        let cfg = load(&toml, &[]).unwrap().threads.pairing;
        assert_eq!(cfg.proxy_key_sha256_bytes(), Some([0xab; 32]));
        assert_eq!(
            cfg.proxy_peer_nets(),
            [
                "10.0.0.0/24".parse().unwrap(),
                "192.0.2.10/32".parse().unwrap()
            ]
        );

        let cfg = load(
            "",
            &[
                ("WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256", digest.as_str()),
                (
                    "WRAPT__THREADS__PAIRING__PROXY_PEERS",
                    "10.0.0.0/24,2001:db8::/64",
                ),
            ],
        )
        .unwrap()
        .threads
        .pairing;
        assert_eq!(cfg.proxy_key_sha256_bytes(), Some([0xab; 32]));
        assert_eq!(
            cfg.proxy_peer_nets(),
            [
                "10.0.0.0/24".parse().unwrap(),
                "2001:db8::/64".parse().unwrap()
            ]
        );
        let cfg = load("", &[("WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256", "")])
            .unwrap()
            .threads
            .pairing;
        assert!(cfg.proxy_key_sha256.is_none());
    }

    #[test]
    fn a_bad_proxy_hash_a_bad_cidr_and_an_every_address_entry_are_refused() {
        for (key, value) in [
            ("WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256", "xyz"),
            ("WRAPT__THREADS__PAIRING__PROXY_PEERS", "10.0.0.0/33"),
            ("WRAPT__THREADS__PAIRING__PROXY_PEERS", "not-a-network"),
            ("WRAPT__THREADS__PAIRING__PROXY_PEERS", "0.0.0.0/0"),
            ("WRAPT__THREADS__PAIRING__PROXY_PEERS", "::/0"),
            (
                "WRAPT__THREADS__PAIRING__PROXY_PEERS",
                "10.0.0.0/24,0.0.0.0/0",
            ),
        ] {
            assert!(
                matches!(
                    load("", &[(key, value)]),
                    Err(ConfigError::Validation { .. })
                ),
                "{key}={value}"
            );
        }
        assert!(load("[threads.pairing]\nproxy_peers = [\"::/0\"]\n", &[]).is_err());
    }

    #[test]
    fn cloud_is_unset_by_default_and_checks_the_template_url_and_runner_image() {
        let cfg = load("", &[]).unwrap().threads;
        assert!(cfg.cloud.aws_template_url.is_none() && cfg.cloud.aws_instance_types.is_empty());
        assert!(cfg.pairing.runner_image.is_none());
        let digest = "c".repeat(64);
        let ok = load(
            "",
            &[
                (
                    "WRAPT__THREADS__CLOUD__AWS_TEMPLATE_URL",
                    "https://wrapt-runner.s3.eu-central-1.amazonaws.com/aws-runner.yaml",
                ),
                (
                    "WRAPT__THREADS__CLOUD__AWS_INSTANCE_TYPES",
                    "t3.large, m6i.xlarge",
                ),
                (
                    "WRAPT__THREADS__PAIRING__RUNNER_IMAGE",
                    format!("registry.example/wrapt/wrapt@sha256:{digest}").as_str(),
                ),
            ],
        )
        .unwrap()
        .threads;
        assert_eq!(ok.cloud.aws_instance_types, ["t3.large", "m6i.xlarge"]);
        assert!(ok.pairing.runner_image.is_some());
        for (key, value) in [
            (
                "WRAPT__THREADS__CLOUD__AWS_TEMPLATE_URL",
                "http://wrapt-runner.s3.amazonaws.com/t.yaml",
            ),
            (
                "WRAPT__THREADS__CLOUD__AWS_TEMPLATE_URL",
                "https://templates.example/aws-runner.yaml",
            ),
            (
                "WRAPT__THREADS__CLOUD__AWS_TEMPLATE_URL",
                "https://s3.amazonaws.com.attacker.example/t.yaml",
            ),
            (
                "WRAPT__THREADS__CLOUD__AWS_TEMPLATE_URL",
                "https://wrapt-runner.s3.amazonaws.com",
            ),
            ("WRAPT__THREADS__CLOUD__AWS_INSTANCE_TYPES", "large"),
            (
                "WRAPT__THREADS__PAIRING__RUNNER_IMAGE",
                "registry.example/wrapt:latest",
            ),
        ] {
            assert!(
                matches!(
                    load("", &[(key, value)]),
                    Err(ConfigError::Validation { .. })
                ),
                "{key}={value}"
            );
        }
        assert!(load("[threads.cloud]\naws_template = \"x\"\n", &[]).is_err());
    }
    #[test]
    fn cloud_aws_installer_url_is_checked_like_the_template_url() {
        assert!(
            load("", &[])
                .unwrap()
                .threads
                .cloud
                .aws_installer_url
                .is_none()
        );
        let ok = load(
            "",
            &[(
                "WRAPT__THREADS__CLOUD__AWS_INSTALLER_URL",
                "https://wrapt-runner.s3.eu-central-1.amazonaws.com/install.sh",
            )],
        )
        .unwrap()
        .threads;
        assert_eq!(
            ok.cloud.aws_installer_url.as_deref(),
            Some("https://wrapt-runner.s3.eu-central-1.amazonaws.com/install.sh")
        );
        for value in [
            "http://wrapt-runner.s3.amazonaws.com/install.sh",
            "https://templates.example/install.sh",
            "https://s3.amazonaws.com.attacker.example/install.sh",
            "https://wrapt-runner.s3.amazonaws.com",
        ] {
            assert!(
                matches!(
                    load("", &[("WRAPT__THREADS__CLOUD__AWS_INSTALLER_URL", value)]),
                    Err(ConfigError::Validation { .. })
                ),
                "{value}"
            );
        }
    }
}
