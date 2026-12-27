//! The install grant (plan D2): an Ed25519 signature by Wrapt's link key over
//! `"wrapt-home-grant.v1\n"` and the grant's canonical JSON, and its verification on the
//! machine, in the order the plan fixes. Pure: no clock, no files; the caller passes `now`
//! and the spent check.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

use super::wire::HomeReason;
use crate::key::{LinkKey, PeerKey};

/// The label the signature covers before the grant's bytes.
pub const GRANT_LABEL: &str = "wrapt-home-grant.v1\n";
/// The clock skew a grant's window allows on each end, in seconds.
pub const GRANT_SKEW_SECS: i64 = 300;
/// The longest lifetime a grant may claim, in seconds.
pub const GRANT_MAX_LIFETIME_SECS: i64 = 600;

/// What a grant asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantOp {
    /// Install Wrapt.
    Install,
    /// Remove the stack an install created.
    Remove,
}

/// The grant, exactly the fields of plan D2. Times are Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeGrant {
    /// `install` or `remove`.
    pub op: GrantOp,
    /// A new UUID.
    pub grant: String,
    /// The pairing id.
    pub pairing: String,
    /// The machine's `SHA256:…` key fingerprint.
    pub fingerprint: String,
    /// The source's `relocation.server` row id.
    pub server: String,
    /// When it was issued.
    pub issued_at: i64,
    /// When it lapses (at most ten minutes after `issued_at`).
    pub expires_at: i64,
    /// Install: `repository@sha256:<64 hex>` of the server image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_image: Option<String>,
    /// Install: the web image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_image: Option<String>,
    /// Install: the local tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Install: the stack's domain, or an IPv4 literal on a home network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Install: the files domain, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_domain: Option<String>,
    /// Install: whether the address is on a home network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_network: Option<bool>,
    /// Install: the hash of the preset setup code (never the code).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_token_sha256: Option<String>,
    /// Remove: the grant id of the install to remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<String>,
}

/// A grant as it travels: the canonical JSON text that was signed and the signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedGrant {
    /// The canonical JSON text of the [`HomeGrant`], exactly the signed bytes.
    pub grant: String,
    /// The Ed25519 signature, standard base64.
    pub signature: String,
}

fn message(text: &str) -> Vec<u8> {
    [GRANT_LABEL.as_bytes(), text.as_bytes()].concat()
}

/// Signs `grant` with the link key.
#[must_use]
pub fn sign_grant(key: &LinkKey, grant: &HomeGrant) -> SignedGrant {
    // A struct of strings, integers and a bool always serializes.
    let text = serde_json::to_string(grant).unwrap_or_default();
    let signature = STANDARD.encode(key.sign(&message(&text)));
    SignedGrant {
        grant: text,
        signature,
    }
}

/// What the machine knows when it verifies a grant.
#[derive(Debug, Clone, Copy)]
pub struct GrantContext<'a> {
    /// The pinned Wrapt key of the machine's confirmed pairing.
    pub wrapt_key: &'a PeerKey,
    /// The machine's pairing id.
    pub pairing: &'a str,
    /// The machine's own key fingerprint.
    pub fingerprint: &'a str,
    /// Now, Unix seconds.
    pub now: i64,
    /// The allowed repository of the server image.
    pub server_repository: &'a str,
    /// The allowed repository of the web image.
    pub web_repository: &'a str,
}

/// Verifies a signed grant in the plan's order: signature, parse, pairing, fingerprint, time
/// window, spent, every field's grammar, image repositories. `is_spent` answers for a grant id.
///
/// # Errors
/// The stable code of the first failed check.
pub fn verify_grant(
    signed: &SignedGrant,
    ctx: &GrantContext<'_>,
    is_spent: impl Fn(&str) -> bool,
) -> Result<HomeGrant, HomeReason> {
    let signature = STANDARD
        .decode(signed.signature.as_bytes())
        .map_err(|_| HomeReason::GrantSignature)?;
    if !ctx.wrapt_key.verify(&message(&signed.grant), &signature) {
        return Err(HomeReason::GrantSignature);
    }
    let grant: HomeGrant =
        serde_json::from_str(&signed.grant).map_err(|_| HomeReason::GrantInvalid)?;
    if grant.pairing != ctx.pairing {
        return Err(HomeReason::GrantPairing);
    }
    if grant.fingerprint != ctx.fingerprint {
        return Err(HomeReason::GrantFingerprint);
    }
    let lifetime = grant.expires_at.saturating_sub(grant.issued_at);
    if !(0..=GRANT_MAX_LIFETIME_SECS).contains(&lifetime)
        || ctx.now < grant.issued_at.saturating_sub(GRANT_SKEW_SECS)
        || ctx.now > grant.expires_at.saturating_add(GRANT_SKEW_SECS)
    {
        return Err(HomeReason::GrantExpired);
    }
    if is_spent(&grant.grant) {
        return Err(HomeReason::GrantUsed);
    }
    check_grammar(&grant)?;
    if grant.op == GrantOp::Install {
        let repository = |image: &Option<String>| {
            image
                .as_deref()
                .and_then(|i| i.split_once('@'))
                .map(|(r, _)| r.to_owned())
        };
        if repository(&grant.server_image).as_deref() != Some(ctx.server_repository)
            || repository(&grant.web_image).as_deref() != Some(ctx.web_repository)
        {
            return Err(HomeReason::ImageNotAllowed);
        }
    }
    Ok(grant)
}

fn check_grammar(grant: &HomeGrant) -> Result<(), HomeReason> {
    let invalid = || HomeReason::GrantInvalid;
    let ok = |condition: bool| condition.then_some(()).ok_or_else(invalid);
    ok(is_uuid(&grant.grant))?;
    ok(is_id(&grant.pairing))?;
    ok(is_id(&grant.server))?;
    match grant.op {
        GrantOp::Install => {
            let home = grant.home_network.ok_or_else(invalid)?;
            ok(grant.install.is_none())?;
            ok(is_image(grant.server_image.as_deref().ok_or_else(invalid)?))?;
            ok(is_image(grant.web_image.as_deref().ok_or_else(invalid)?))?;
            ok(is_tag(grant.tag.as_deref().ok_or_else(invalid)?))?;
            ok(is_domain(
                grant.domain.as_deref().ok_or_else(invalid)?,
                home,
            ))?;
            ok(grant
                .files_domain
                .as_deref()
                .is_none_or(|d| is_domain(d, home)))?;
            ok(is_sha256_hex(
                grant.setup_token_sha256.as_deref().ok_or_else(invalid)?,
            ))?;
        }
        GrantOp::Remove => {
            ok(is_uuid(grant.install.as_deref().ok_or_else(invalid)?))?;
            ok(grant.server_image.is_none()
                && grant.web_image.is_none()
                && grant.tag.is_none()
                && grant.domain.is_none()
                && grant.files_domain.is_none()
                && grant.home_network.is_none()
                && grant.setup_token_sha256.is_none())?;
        }
    }
    Ok(())
}

/// Lower-case hyphenated UUID text (8-4-4-4-12).
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// A short id of the pairing and the server row.
fn is_id(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_tag(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `repository@sha256:<64 lower-case hex>`.
fn is_image(text: &str) -> bool {
    text.split_once("@sha256:")
        .is_some_and(|(repository, hex)| is_repository(repository) && is_sha256_hex(hex))
}

/// A docker repository: an optional `host[:port]/` and lower-case path components.
fn is_repository(text: &str) -> bool {
    let parts: Vec<&str> = text.split('/').collect();
    let (host, path) = match parts.as_slice() {
        [first, rest @ ..]
            if !rest.is_empty() && (first.contains(['.', ':']) || *first == "localhost") =>
        {
            (Some(*first), rest)
        }
        all => (None, all),
    };
    host.is_none_or(is_registry_host)
        && !path.is_empty()
        && path.iter().all(|c| is_path_component(c))
}

fn is_registry_host(text: &str) -> bool {
    let (name, port) = match text.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (text, None),
    };
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
        && port.is_none_or(|p| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

/// `[a-z0-9]+` runs joined by one of `.`, `_`, `__` or dashes.
fn is_path_component(text: &str) -> bool {
    let bytes = text.as_bytes();
    let alnum = |b: u8| b.is_ascii_digit() || b.is_ascii_lowercase();
    if bytes.is_empty() || !alnum(bytes[0]) || !alnum(bytes[bytes.len() - 1]) {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if alnum(bytes[i]) {
            i += 1;
            continue;
        }
        // A separator run between two alphanumerics.
        let rest = &text[i..];
        let run = if rest.starts_with("__") {
            2
        } else if rest.starts_with(['.', '_']) {
            1
        } else if rest.starts_with('-') {
            rest.bytes().take_while(|b| *b == b'-').count()
        } else {
            return false;
        };
        i += run;
        if i >= bytes.len() || !alnum(bytes[i]) {
            return false;
        }
    }
    true
}

/// A domain name of lower-case labels, or (only on a home network) an IPv4 literal.
fn is_domain(text: &str, home_network: bool) -> bool {
    if text.is_empty() || text.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = text.split('.').collect();
    // Four all-digit labels are an address, never a name.
    if labels.len() == 4
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()))
    {
        return home_network && labels.iter().all(|l| is_octet(l));
    }
    labels.iter().all(|label| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

fn is_octet(text: &str) -> bool {
    text.len() <= 3 && (text == "0" || !text.starts_with('0')) && text.parse::<u8>().is_ok()
}
