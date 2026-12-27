//! The pieces of "create a server that runs Wrapt" that reach another machine (OV4g plan D3): the
//! cloud-init block (DigitalOcean user data), the AWS quick-create link, and the one command for an
//! own server. The setup code's hash appears in the hash file of the cloud-init block, in the AWS
//! link (a quick-create link cannot fill hidden parameters), and in the own-server command line,
//! nowhere else. It is published, and proves nothing by itself: for a server a move creates it is
//! the hash of a move key's public key, and the move proves the key, which never leaves the
//! computer that made it, by a signature (plan `2026-12-14-move-key-verifier`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::digest::{SHA256, digest};
use url::Url;

/// The server installer, byte for byte what `GET /move/install-server.sh` serves.
pub const INSTALLER: &str = include_str!("../../assets/server/install-server.sh");
/// The CloudFormation template, what `GET /move/aws-wrapt.yaml` serves.
pub const AWS_TEMPLATE: &str = include_str!("../../assets/server/aws-wrapt.yaml");
const CLOUD_INIT: &str = include_str!("../../assets/server/cloud-init.yaml");
/// The line that ends the installer's here-document in [`own_server_command`].
const HEREDOC_END: &str = "WRAPT_INSTALLER";

/// Why a rendering was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstallError {
    /// The AWS template address is not an https URL.
    #[error("the AWS template address must be an https URL")]
    TemplateUrl,
    /// The installer address is missing or not an https URL: a server on AWS cannot reach this
    /// computer, so the link never falls back to this Wrapt's own route.
    #[error("the AWS link needs an https installer address")]
    InstallerUrl,
}

/// What every way of creating a server needs to know.
#[derive(Clone)]
pub struct ServerInstall {
    /// A short name for the server (AWS stack and `ServerName`, lowercase letters, digits, hyphens).
    pub name: String,
    /// The app's host name.
    pub domain: String,
    /// The files host name (`files.<domain>` unless the admin chose another).
    pub files_domain: String,
    /// The setup code's hash, 64 lowercase hex digits: a move key's hash
    /// (`crypto::move_key_hash`), or the SHA-256 of an earlier row's `wsetup_` code.
    pub setup_token_sha256: String,
    /// `[relocation.servers] cli_url`.
    pub cli_url: String,
    /// `[relocation.servers] cli_sha256`.
    pub cli_sha256: String,
    /// `[relocation.servers] installer_url`, when set.
    pub installer_url: Option<String>,
    /// `[relocation.servers] installer_sha256`; the embedded installer's hash when unset.
    pub installer_sha256: Option<String>,
    /// `[relocation.servers] image`, when set.
    pub image: Option<String>,
    /// The server answers on a home network (Caddy's own certificate authority).
    pub home_network: bool,
    /// The origin of the Wrapt that serves `/move/...` (this one), without a trailing slash.
    pub source_origin: String,
    /// The AWS region of the console link.
    pub region: String,
    /// The EC2 instance type.
    pub instance_type: String,
}

impl std::fmt::Debug for ServerInstall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerInstall")
            .field("name", &self.name)
            .field("domain", &self.domain)
            .finish_non_exhaustive()
    }
}

/// The SHA-256 of the embedded installer, as 64 lowercase hex digits.
#[must_use]
pub fn installer_sha256() -> String {
    hex(digest(&SHA256, INSTALLER.as_bytes()).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl ServerInstall {
    /// `files.<domain>`: the files host when the admin did not choose one.
    #[must_use]
    pub fn default_files_domain(domain: &str) -> String {
        format!("files.{domain}")
    }

    fn installer_hash(&self) -> String {
        self.installer_sha256
            .clone()
            .unwrap_or_else(installer_sha256)
    }
}

/// A double-quoted YAML scalar (JSON-style escapes).
fn yaml_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Fills `{{name}}` placeholders in one pass, so a value is never searched for placeholders.
fn render(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len() + 4096);
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match values.iter().find(|(k, _)| *k == name) {
            Some((_, v)) => out.push_str(v),
            None => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// The `#cloud-config` block for a DigitalOcean droplet: the installer (`0700`), the hash file
/// (`0600`, the only place the hash appears) and the command that runs the installer with the
/// path of that file.
#[must_use]
pub fn cloud_init(i: &ServerInstall) -> String {
    let mut extra = String::new();
    if let Some(image) = &i.image {
        extra.push_str(", --image, ");
        extra.push_str(&yaml_str(image));
    }
    if i.home_network {
        extra.push_str(", --home-network");
    }
    render(
        CLOUD_INIT,
        &[
            ("installer_b64", yaml_str(&STANDARD.encode(INSTALLER))),
            ("domain", yaml_str(&i.domain)),
            ("files_domain", yaml_str(&i.files_domain)),
            (
                "setup_token_sha256",
                yaml_str(&format!("{}\n", i.setup_token_sha256)),
            ),
            ("cli_url", yaml_str(&i.cli_url)),
            ("cli_sha256", yaml_str(&i.cli_sha256)),
            ("extra_args", extra),
        ],
    )
}

/// A URL component: everything but the unreserved characters is percent-encoded.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The AWS quick-create link: the region's console, the operator's S3 copy of the template, the
/// stack name and every parameter, URL-encoded. The hash is a plain parameter (AWS ignores `NoEcho`
/// in a link); no AWS credential is ever part of it.
///
/// # Errors
/// [`InstallError::TemplateUrl`] when `template_url` is not an https URL;
/// [`InstallError::InstallerUrl`] when the installer address is unset or not an https URL.
pub fn aws_quick_create_link(i: &ServerInstall, template_url: &str) -> Result<Url, InstallError> {
    let template = Url::parse(template_url).map_err(|_| InstallError::TemplateUrl)?;
    if template.scheme() != "https" || !template.has_host() {
        return Err(InstallError::TemplateUrl);
    }
    let installer_url = i
        .installer_url
        .clone()
        .filter(|u| Url::parse(u).is_ok_and(|u| u.scheme() == "https" && u.has_host()))
        .ok_or(InstallError::InstallerUrl)?;
    let installer_sha = i.installer_hash();
    let mut params = vec![
        ("Domain", i.domain.as_str()),
        ("FilesDomain", i.files_domain.as_str()),
        ("SetupTokenSha256", i.setup_token_sha256.as_str()),
        ("InstallerUrl", installer_url.as_str()),
        ("InstallerSha256", installer_sha.as_str()),
        ("CliUrl", i.cli_url.as_str()),
        ("CliSha256", i.cli_sha256.as_str()),
        ("InstanceType", i.instance_type.as_str()),
        ("ServerName", i.name.as_str()),
    ];
    if let Some(image) = &i.image {
        params.push(("Image", image.as_str()));
    }
    let mut link = format!(
        "https://{region}.console.aws.amazon.com/cloudformation/home?region={region}#/stacks/create/review?templateURL={}&stackName={}",
        encode(template_url),
        encode(&format!("wrapt-server-{}", i.name)),
        region = encode(&i.region),
    );
    for (key, value) in params {
        link.push_str("&param_");
        link.push_str(key);
        link.push('=');
        link.push_str(&encode(value));
    }
    Url::parse(&link).map_err(|_| InstallError::TemplateUrl)
}

/// A shell word: bare when it has only safe characters, else single-quoted.
fn shell_word(value: &str) -> String {
    let bare = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/:@=+%,-".contains(c));
    if bare {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// The one command for an own server. The hash is on the command line (visible to the server's
/// other local users and its shell history until the move claims it: a recorded residual, one
/// use). With `installer_url` it downloads the installer; without it, a here-document embeds the
/// script to paste.
#[must_use]
pub fn own_server_command(i: &ServerInstall) -> String {
    let mut args = format!(
        "--domain {} --setup-token-sha256 {} --cli-url {} --cli-sha256 {}",
        shell_word(&i.domain),
        i.setup_token_sha256,
        shell_word(&i.cli_url),
        shell_word(&i.cli_sha256),
    );
    if i.files_domain != ServerInstall::default_files_domain(&i.domain) {
        args = args.replacen(
            " --setup-token-sha256",
            &format!(
                " --files-domain {} --setup-token-sha256",
                shell_word(&i.files_domain)
            ),
            1,
        );
    }
    if let Some(image) = &i.image {
        args.push_str(&format!(" --image {}", shell_word(image)));
    }
    if i.home_network {
        args.push_str(" --home-network");
    }
    match &i.installer_url {
        Some(url) => format!("curl -fsSL {} | sudo sh -s -- {args}", shell_word(url)),
        None => format!("sudo sh -s -- {args} <<'{HEREDOC_END}'\n{INSTALLER}{HEREDOC_END}"),
    }
}
