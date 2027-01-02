//! `[relocation]` settings (plan D9).
//!
//! The seal key seals what a move keeps in the database (session keys, the bundle key, one-time
//! links, imported keys). In `development` and `test` a fixed public key is used when none is
//! set (with one warning per process), so the owner's app keeps starting; it is public: never
//! rely on it for anything that matters. A self-hosted server without the key still starts, and
//! the config loads: connecting or receiving a move is what refuses, through
//! [`RelocationConfig::seal_key_required`], naming `wrapt server upgrade`.

use std::path::PathBuf;
use std::sync::Once;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use wrapt_config::Secret;

use crate::crypto::Key32;

/// The seal key used in `development` and `test` when none is configured. Public by design.
pub const DEV_SEAL_KEY: [u8; 32] = *b"wrapt-development-seal-is-public";
/// The default size of a bundle part: 8 MiB.
pub const DEFAULT_PART_BYTES: u64 = 8 * 1024 * 1024;
/// The default time the freeze waits for the instance to go quiet: 15 minutes.
pub const DEFAULT_FREEZE_TIMEOUT_S: u64 = 900;
/// The smallest part size the configuration accepts.
pub const MIN_PART_BYTES: u64 = 4 * 1024;
/// The largest: a part is one request body, and the protocol's limit on parts is 8 MiB.
pub const MAX_PART_BYTES: u64 = 8 * 1024 * 1024;

/// Environments in which the fallback seal key is allowed.
const FALLBACK_ENVIRONMENTS: [&str; 2] = ["development", "test"];

static WARN_ONCE: Once = Once::new();

/// Why the seal key cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SealKeyError {
    /// No key is configured outside `development` and `test`.
    #[error(
        "relocation.seal_key is not set: run `wrapt server upgrade` to generate it \
         (WRAPT__RELOCATION__SEAL_KEY, base64 of 32 bytes)"
    )]
    Missing,
    /// The configured value is not base64 of 32 bytes.
    #[error("relocation.seal_key: must be base64 of exactly 32 bytes (openssl rand -base64 32)")]
    Invalid,
}

/// The `[relocation]` section. An absent section is valid.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RelocationConfig {
    /// The seal key: base64 of 32 random bytes. Environment variable
    /// `WRAPT__RELOCATION__SEAL_KEY`. An empty value reads as unset.
    #[serde(default, deserialize_with = "wrapt_config::empty_is_unset")]
    pub seal_key: Option<Secret>,
    /// The directory of `pg_dump` and `pg_restore` (the self-host image sets
    /// `/usr/lib/postgresql/17/bin`); `PATH` when unset.
    #[serde(default)]
    pub pg_bin_dir: Option<PathBuf>,
    /// The folder of the database, on a computer where `wrapt` runs Postgres itself: a move
    /// checks that it has room there. Unset, nobody can tell.
    #[serde(default)]
    pub database_dir: Option<PathBuf>,
    /// The most ciphertext bytes of one bundle part.
    #[serde(default = "default_part_bytes")]
    pub part_bytes: u64,
    /// How long the freeze waits for the instance to go quiet, in seconds.
    #[serde(default = "default_freeze_timeout_s")]
    pub freeze_timeout_s: u64,
    /// `[relocation.servers]`: how a server that runs Wrapt is created (OV4g). All unset by
    /// default.
    #[serde(default)]
    pub servers: ServersConfig,
}

/// The `[relocation.servers]` section (OV4g plan D10): the downloads and the image a server that
/// Wrapt creates uses. Every field is unset by default; without `cli_url` and `cli_sha256`
/// every server choice says it is not set up. Environment names follow the usual pattern
/// (`WRAPT__RELOCATION__SERVERS__CLI_URL`, ...). An empty value reads as unset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ServersConfig {
    /// Where the `wrapt` command-line program is downloaded from (https).
    #[serde(default, deserialize_with = "empty_to_none")]
    pub cli_url: Option<String>,
    /// The SHA-256 of that download: 64 lowercase hex digits.
    #[serde(default, deserialize_with = "empty_to_none")]
    pub cli_sha256: Option<String>,
    /// Where the server installer script is served from (https); the own-server command and the
    /// AWS template use it. Unset: the command embeds the script.
    #[serde(default, deserialize_with = "empty_to_none")]
    pub installer_url: Option<String>,
    /// The SHA-256 of the installer at `installer_url`.
    #[serde(default, deserialize_with = "empty_to_none")]
    pub installer_sha256: Option<String>,
    /// The server image the installer runs instead of its default. A paired machine needs it
    /// pinned: `repository@sha256:<hex>` or `repository:tag@sha256:<hex>`.
    #[serde(default, deserialize_with = "empty_to_none")]
    pub image: Option<String>,
    /// The web image of a paired machine's stack, pinned like `image` (OV4g2).
    #[serde(default, deserialize_with = "empty_to_none")]
    pub web_image: Option<String>,
    /// The https S3 address the operator uploaded `aws-wrapt.yaml` to.
    #[serde(default, deserialize_with = "empty_to_none")]
    pub aws_template_url: Option<String>,
}

fn empty_to_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty()))
}

fn is_https_url(text: &str) -> bool {
    url::Url::parse(text).is_ok_and(|u| u.scheme() == "https" && u.has_host())
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// An image reference pinned by digest: `repository@sha256:<64 lowercase hex>`, optionally with
/// a tag before the digest (`repository:tag@sha256:<hex>`). The tag is dropped: only the digest
/// decides what runs (OV4g2 plan D11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedImage {
    /// The repository, such as `ghcr.io/example/wrapt`.
    pub repository: String,
    /// The 64 lowercase hex digits after `sha256:`.
    pub digest: String,
}

impl PinnedImage {
    /// Parses a pinned reference; `None` for anything else (no digest, a short or upper-case
    /// digest, a bad repository or tag).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (name, digest) = text.split_once("@sha256:")?;
        if !is_sha256_hex(digest) {
            return None;
        }
        // A tag is the part after the last `:` that follows the last `/` (before it a `:` is a
        // registry port).
        let last = name.rfind('/').map_or(0, |i| i + 1);
        let repository = match name[last..].find(':') {
            Some(i) => {
                let tag = &name[last + i + 1..];
                if !valid_tag(tag) {
                    return None;
                }
                &name[..last + i]
            }
            None => name,
        };
        valid_repository(repository).then(|| Self {
            repository: repository.to_owned(),
            digest: digest.to_owned(),
        })
    }

    /// The form the install grant carries: `repository@sha256:<hex>`.
    #[must_use]
    pub fn reference(&self) -> String {
        format!("{}@sha256:{}", self.repository, self.digest)
    }

    /// The local tag the machine gives the image: `wrapt-home-` and the first 12 digits.
    #[must_use]
    pub fn local_tag(&self) -> String {
        format!("wrapt-home-{}", &self.digest[..12])
    }
}

fn valid_tag(tag: &str) -> bool {
    let mut chars = tag.chars();
    tag.len() <= 128
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// A repository: lower-case path components of letters, digits and `._-`, the first one may
/// carry a registry port.
fn valid_repository(repository: &str) -> bool {
    if repository.is_empty() || repository.len() > 255 {
        return false;
    }
    repository.split('/').enumerate().all(|(i, part)| {
        let (name, port) = match part.split_once(':') {
            Some((name, port)) if i == 0 => (name, Some(port)),
            _ => (part, None),
        };
        !name.is_empty()
            && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && name.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && name.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')
            })
            && !name.contains("..")
            && port.is_none_or(|p| {
                !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit())
            })
    })
}

impl ServersConfig {
    /// The server and web images of a paired machine's stack, when both are set and pinned by
    /// digest; without them no machine can be promoted.
    #[must_use]
    pub fn home_images(&self) -> Option<(PinnedImage, PinnedImage)> {
        Some((
            PinnedImage::parse(self.image.as_deref()?)?,
            PinnedImage::parse(self.web_image.as_deref()?)?,
        ))
    }

    /// The `wrapt` download `(url, sha256)` when both are set; without it no server can be
    /// created.
    #[must_use]
    pub fn cli(&self) -> Option<(&str, &str)> {
        Some((self.cli_url.as_deref()?, self.cli_sha256.as_deref()?))
    }

    fn check(&self, fields: &mut Vec<String>) {
        for (name, value) in [
            ("cli_url", &self.cli_url),
            ("installer_url", &self.installer_url),
            ("aws_template_url", &self.aws_template_url),
        ] {
            if let Some(v) = value
                && !is_https_url(v)
            {
                fields.push(format!(
                    "relocation.servers.{name}: must be an https address"
                ));
            }
        }
        for (name, value) in [
            ("cli_sha256", &self.cli_sha256),
            ("installer_sha256", &self.installer_sha256),
        ] {
            if let Some(v) = value
                && !is_sha256_hex(v)
            {
                fields.push(format!(
                    "relocation.servers.{name}: must be 64 lowercase hex digits (a SHA-256)"
                ));
            }
        }
    }
}

fn default_part_bytes() -> u64 {
    DEFAULT_PART_BYTES
}

fn default_freeze_timeout_s() -> u64 {
    DEFAULT_FREEZE_TIMEOUT_S
}

impl Default for RelocationConfig {
    fn default() -> Self {
        Self {
            seal_key: None,
            pg_bin_dir: None,
            database_dir: None,
            part_bytes: DEFAULT_PART_BYTES,
            freeze_timeout_s: DEFAULT_FREEZE_TIMEOUT_S,
            servers: ServersConfig::default(),
        }
    }
}

fn decode(text: &str) -> Option<Key32> {
    let bytes = STANDARD.decode(text.trim()).ok()?;
    Key32::from_slice(&bytes).ok()
}

impl RelocationConfig {
    /// The seal key for the environment `env_name`: the configured key, or the public development
    /// key in `development` and `test` (a warning is logged once).
    ///
    /// # Errors
    /// [`SealKeyError::Invalid`] for a configured value that is not base64 of 32 bytes;
    /// [`SealKeyError::Missing`] outside development and test when none is configured. Callers
    /// that need the key (connecting or receiving a move) surface the message; the configuration
    /// itself still loads without it.
    pub fn seal_key_required(&self, env_name: &str) -> Result<Key32, SealKeyError> {
        match &self.seal_key {
            Some(secret) => decode(secret.expose()).ok_or(SealKeyError::Invalid),
            None if FALLBACK_ENVIRONMENTS.contains(&env_name) => {
                WARN_ONCE.call_once(|| {
                    tracing::warn!(
                        environment = env_name,
                        "relocation.seal_key is not set: using the public development seal key; \
                         set WRAPT__RELOCATION__SEAL_KEY outside development"
                    );
                });
                Ok(Key32::new(DEV_SEAL_KEY))
            }
            None => Err(SealKeyError::Missing),
        }
    }

    /// Cross-field checks, as field messages for the app's configuration report. A missing seal
    /// key is not a configuration error (the server starts without it); a malformed one is.
    #[must_use]
    pub fn check(&self) -> Vec<String> {
        let mut fields = Vec::new();
        if let Some(secret) = &self.seal_key
            && decode(secret.expose()).is_none()
        {
            fields.push(SealKeyError::Invalid.to_string());
        }
        if !(MIN_PART_BYTES..=MAX_PART_BYTES).contains(&self.part_bytes) {
            fields.push(format!(
                "relocation.part_bytes: must be between {MIN_PART_BYTES} and {MAX_PART_BYTES}"
            ));
        }
        if self.freeze_timeout_s == 0 {
            fields.push("relocation.freeze_timeout_s: must be at least 1".to_owned());
        }
        self.servers.check(&mut fields);
        fields
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn parse(toml: &str) -> RelocationConfig {
        toml::from_str(toml).unwrap()
    }

    #[test]
    fn an_absent_section_has_the_documented_defaults() {
        let c = parse("");
        assert!(c.seal_key.is_none() && c.pg_bin_dir.is_none());
        assert_eq!(c.part_bytes, 8 * 1024 * 1024);
        assert_eq!(c.freeze_timeout_s, 900);
        assert!(c.check().is_empty());
    }

    #[test]
    fn development_and_test_fall_back_to_the_public_key_and_others_refuse_naming_the_fix() {
        let c = RelocationConfig::default();
        for env in ["development", "test"] {
            assert!(
                c.seal_key_required(env)
                    .unwrap()
                    .ct_eq(&Key32::new(DEV_SEAL_KEY))
            );
        }
        let err = c.seal_key_required("selfhost").unwrap_err();
        assert_eq!(err, SealKeyError::Missing);
        assert!(err.to_string().contains("wrapt server upgrade"), "{err}");
        // The configuration itself loads and checks without the key.
        assert!(c.check().is_empty());
    }

    #[test]
    fn a_configured_key_is_used_everywhere_and_a_bad_one_is_reported() {
        let good = STANDARD.encode([7u8; 32]);
        let c = parse(&format!("seal_key = \"{good}\""));
        for env in ["development", "selfhost", "production"] {
            assert!(
                c.seal_key_required(env)
                    .unwrap()
                    .ct_eq(&Key32::new([7u8; 32]))
            );
        }
        for bad in [STANDARD.encode([7u8; 16]), "not base64!".to_owned()] {
            let c = parse(&format!("seal_key = \"{bad}\""));
            assert_eq!(
                c.seal_key_required("selfhost").err(),
                Some(SealKeyError::Invalid)
            );
            assert_eq!(c.check().len(), 1);
            assert!(c.check()[0].contains("relocation.seal_key"));
        }
    }

    #[test]
    fn an_empty_key_reads_as_unset_and_the_key_never_prints() {
        let c = parse("seal_key = \"\"");
        assert!(c.seal_key.is_none());
        let good = STANDARD.encode([9u8; 32]);
        let c = parse(&format!("seal_key = \"{good}\""));
        assert!(!format!("{c:?}").contains(&good));
        assert!(!toml::to_string(&c).unwrap().contains(&good));
    }

    #[test]
    fn part_size_and_timeout_are_bounded_and_unknown_fields_refused() {
        assert_eq!(parse("part_bytes = 100").check().len(), 1);
        assert_eq!(parse("part_bytes = 99999999").check().len(), 1);
        assert!(parse("part_bytes = 65536").check().is_empty());
        assert_eq!(parse("freeze_timeout_s = 0").check().len(), 1);
        assert!(toml::from_str::<RelocationConfig>("surprise = 1").is_err());
        assert_eq!(
            parse("pg_bin_dir = \"/usr/lib/postgresql/17/bin\"")
                .pg_bin_dir
                .unwrap(),
            PathBuf::from("/usr/lib/postgresql/17/bin")
        );
    }

    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn the_servers_section_is_unset_by_default_and_reads_every_field() {
        let c = parse("");
        assert_eq!(c.servers, ServersConfig::default());
        assert!(c.servers.cli().is_none());
        let c = parse(&format!(
            "[servers]\ncli_url = \"https://dl.example/wrapt\"\ncli_sha256 = \"{HASH}\"\n\
             installer_url = \"https://dl.example/install-server.sh\"\ninstaller_sha256 = \"{HASH}\"\n\
             image = \"registry.example/wrapt:1\"\naws_template_url = \"https://s3.example/aws-wrapt.yaml\"\n"
        ));
        assert!(c.check().is_empty(), "{:?}", c.check());
        let (url, sha) = c.servers.cli().unwrap();
        assert_eq!((url, sha), ("https://dl.example/wrapt", HASH));
        assert_eq!(c.servers.image.as_deref(), Some("registry.example/wrapt:1"));
    }

    #[test]
    fn a_pinned_image_reads_with_and_without_a_tag() {
        let digest = "0123456789abcdef".repeat(4);
        for (text, repository) in [
            (
                format!("ghcr.io/example/wrapt@sha256:{digest}"),
                "ghcr.io/example/wrapt",
            ),
            (
                format!("ghcr.io/example/wrapt:1.2.3@sha256:{digest}"),
                "ghcr.io/example/wrapt",
            ),
            (
                format!("registry.example:5000/wrapt@sha256:{digest}"),
                "registry.example:5000/wrapt",
            ),
            (
                format!("registry.example:5000/wrapt:v1@sha256:{digest}"),
                "registry.example:5000/wrapt",
            ),
        ] {
            let image = PinnedImage::parse(&text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(image.repository, repository, "{text}");
            assert_eq!(image.digest, digest, "{text}");
            assert_eq!(image.reference(), format!("{repository}@sha256:{digest}"));
            assert_eq!(image.local_tag(), "wrapt-home-0123456789ab");
        }
    }

    #[test]
    fn an_image_that_is_not_pinned_by_a_full_lower_case_digest_is_refused() {
        let digest = "0123456789abcdef".repeat(4);
        for text in [
            "ghcr.io/example/wrapt".to_owned(),
            "ghcr.io/example/wrapt:1.2.3".to_owned(),
            "ghcr.io/example/wrapt:latest@sha256:".to_owned(),
            format!("ghcr.io/example/wrapt@sha256:{}", &digest[..63]),
            format!("ghcr.io/example/wrapt@sha256:{digest}0"),
            format!("ghcr.io/example/wrapt@sha256:{}", digest.to_uppercase()),
            format!("ghcr.io/example/wrapt@sha512:{digest}"),
            format!("GHCR.io/example/wrapt@sha256:{digest}"),
            format!("ghcr.io/example/wrapt:bad tag@sha256:{digest}"),
            format!("ghcr.io/example//wrapt@sha256:{digest}"),
            format!("ghcr.io/example/../wrapt@sha256:{digest}"),
            format!("@sha256:{digest}"),
            format!("ghcr.io/example/wrapt;rm@sha256:{digest}"),
        ] {
            assert!(PinnedImage::parse(&text).is_none(), "{text}");
        }
    }

    #[test]
    fn the_home_images_need_both_pinned() {
        let pinned = |name: &str| format!("registry.example/{name}@sha256:{}", "ab".repeat(32));
        let both = parse(&format!(
            "[servers]\nimage = \"{}\"\nweb_image = \"{}\"\n",
            pinned("wrapt"),
            pinned("wrapt-web")
        ));
        let (server, web) = both.servers.home_images().expect("both are pinned");
        assert_eq!(server.repository, "registry.example/wrapt");
        assert_eq!(web.repository, "registry.example/wrapt-web");
        assert!(both.check().is_empty());
        for toml in [
            "".to_owned(),
            format!("[servers]\nimage = \"{}\"", pinned("wrapt")),
            format!("[servers]\nweb_image = \"{}\"", pinned("wrapt-web")),
            format!(
                "[servers]\nimage = \"registry.example/wrapt:1\"\nweb_image = \"{}\"",
                pinned("wrapt-web")
            ),
        ] {
            assert!(parse(&toml).servers.home_images().is_none(), "{toml}");
        }
    }

    #[test]
    fn empty_server_values_read_as_unset() {
        let c =
            parse("[servers]\ncli_url = \"\"\ncli_sha256 = \"\"\nimage = \"\"\nweb_image = \"\"\n");
        assert_eq!(c.servers, ServersConfig::default());
        assert!(c.check().is_empty());
    }

    #[test]
    fn a_server_address_must_be_https_and_a_hash_64_lowercase_hex() {
        for toml in [
            "[servers]\ncli_url = \"http://dl.example/wrapt\"".to_owned(),
            "[servers]\ninstaller_url = \"ftp://dl.example/x\"".to_owned(),
            "[servers]\naws_template_url = \"not a url\"".to_owned(),
            "[servers]\ncli_sha256 = \"abc\"".to_owned(),
            format!("[servers]\ninstaller_sha256 = \"{}\"", HASH.to_uppercase()),
        ] {
            assert_eq!(parse(&toml).check().len(), 1, "{toml}");
        }
        assert!(toml::from_str::<RelocationConfig>("[servers]\nsurprise = 1").is_err());
    }

    #[test]
    fn the_cli_pair_is_given_only_when_both_halves_are_set() {
        assert!(
            parse("[servers]\ncli_url = \"https://dl.example/w\"")
                .servers
                .cli()
                .is_none()
        );
        assert!(
            parse(&format!("[servers]\ncli_sha256 = \"{HASH}\""))
                .servers
                .cli()
                .is_none()
        );
    }
}
