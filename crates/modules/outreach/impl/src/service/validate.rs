//! Pure checks of a send request: recipients, header values, sizes, the shape of a source and of
//! the CRM keys, the request fingerprint and the server-derived idempotency key. No I/O.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::FieldError;
use wrapt_outreach_api::{
    MAX_BODY_BYTES, MAX_RECIPIENTS, MAX_SUBJECT_CHARS, OutreachSendBody, SourceKind, SourceRef,
    codes,
};

/// Most CRM keys a message may name.
pub(crate) const MAX_SUBJECT_REFS: usize = 20;

fn has_break(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\r' | '\n' | '\0'))
}

fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.len() <= 18 && text.bytes().all(|b| b.is_ascii_digit())
}

/// `P-12` with the prefix `P`: the prefix, a dash and a positive number.
fn numbered(text: &str, prefix: &str) -> bool {
    text.strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|n| all_digits(n) && n != "0" && !n.starts_with('0'))
}

/// Whether `reference` has the shape its kind asks for (addendum section 2.1). Shape only: the
/// read check belongs to the owning module.
#[must_use]
pub(crate) fn source_shape_ok(source: &SourceRef) -> bool {
    let r = source.reference.as_str();
    match source.kind {
        SourceKind::CrmPerson => numbered(r, "P"),
        SourceKind::CrmCompany => numbered(r, "C"),
        SourceKind::Proposal => numbered(r, "PC"),
        SourceKind::Meeting => numbered(r, "M"),
        SourceKind::LoopRun => r
            .split_once("/run-")
            .is_some_and(|(l, n)| numbered(l, "L") && all_digits(n) && !n.starts_with('0')),
        SourceKind::CampaignPartner => r.parse::<Uuid>().is_ok() && r.len() == 36,
    }
}

/// The kind a CRM subject key belongs to, `None` when it is neither `P-n` nor `C-n`.
#[must_use]
pub(crate) fn subject_kind(key: &str) -> Option<SourceKind> {
    if numbered(key, "P") {
        Some(SourceKind::CrmPerson)
    } else if numbered(key, "C") {
        Some(SourceKind::CrmCompany)
    } else {
        None
    }
}

/// A syntactically plausible address: one `@`, a local part and a dotted domain of printable
/// ASCII, no spaces, quotes, commas or angle brackets.
#[must_use]
pub(crate) fn address_ok(address: &str) -> bool {
    if address.len() > 254 || !address.is_ascii() {
        return false;
    }
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    if local.is_empty() || local.len() > 64 || domain.contains('@') {
        return false;
    }
    let local_ok = local
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_`{|}~.-".contains(&b))
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..");
    let labels: Vec<&str> = domain.split('.').collect();
    let domain_ok = labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    local_ok && domain_ok
}

/// Every field problem of `body`, with the pointers of the REST body. Empty when it is valid.
#[must_use]
pub(crate) fn check(body: &OutreachSendBody) -> Vec<FieldError> {
    let mut out = Vec::new();
    let total = body.to.len() + body.cc.len();
    if body.to.is_empty() || total > MAX_RECIPIENTS {
        out.push(FieldError::new(
            "/to",
            codes::TOO_MANY_RECIPIENTS,
            "A message goes to 1 to 20 recipients, to and cc together.",
        ));
    }
    for (field, list) in [("to", &body.to), ("cc", &body.cc)] {
        for (i, address) in list.iter().enumerate() {
            let pointer = format!("/{field}/{i}");
            if has_break(address) {
                out.push(FieldError::new(
                    pointer,
                    codes::HEADER_INJECTION,
                    "An address has a line break.",
                ));
            } else if !address_ok(address) {
                out.push(FieldError::new(
                    pointer,
                    codes::INVALID_RECIPIENT,
                    "This is not a valid email address.",
                ));
            }
        }
    }
    if has_break(&body.subject) {
        out.push(FieldError::new(
            "/subject",
            codes::HEADER_INJECTION,
            "The subject has a line break.",
        ));
    } else if body.subject.trim().is_empty() || body.subject.chars().count() > MAX_SUBJECT_CHARS {
        out.push(FieldError::new(
            "/subject",
            codes::SUBJECT_TOO_LONG,
            "The subject is 1 to 200 characters.",
        ));
    }
    if body.body_md.trim().is_empty() || body.body_md.len() > MAX_BODY_BYTES {
        out.push(FieldError::new(
            "/body_md",
            codes::BODY_TOO_LARGE,
            "The body is 1 byte to 100 KiB.",
        ));
    }
    if let Some(source) = &body.source_ref
        && !source_shape_ok(source)
    {
        out.push(FieldError::new(
            "/source_ref",
            codes::SOURCE_FORBIDDEN,
            "The source reference does not fit its kind.",
        ));
    }
    if body.subject_refs.len() > MAX_SUBJECT_REFS {
        out.push(FieldError::new(
            "/subject_refs",
            codes::SOURCE_FORBIDDEN,
            "Name at most 20 CRM keys.",
        ));
    } else {
        for (i, key) in body.subject_refs.iter().enumerate() {
            if subject_kind(key).is_none() {
                out.push(FieldError::new(
                    format!("/subject_refs/{i}"),
                    codes::SOURCE_FORBIDDEN,
                    "A subject is a CRM person (P-n) or company (C-n) key.",
                ));
            }
        }
    }
    out
}

/// The server-derived key of a person's send: `user:<sender>:<header key>`.
#[must_use]
pub(crate) fn server_key(sender: Uuid, header_key: &str) -> String {
    format!("user:{sender}:{header_key}")
}

/// The SHA-256 (hex) of the canonical JSON of the semantic fields of a message.
#[must_use]
pub(crate) fn fingerprint(body: &OutreachSendBody) -> String {
    let source = body
        .source_ref
        .as_ref()
        .map(|s| json!([s.kind.as_str(), s.reference]));
    let canonical = json!([
        body.to,
        body.cc,
        body.subject,
        body.body_md,
        source,
        body.subject_refs
    ]);
    let digest = Sha256::digest(canonical.to_string().as_bytes());
    digest.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The distinct recipient domains, lowercased and sorted (never an address), for the audit.
#[must_use]
pub(crate) fn domains(to: &[String], cc: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = to
        .iter()
        .chain(cc)
        .filter_map(|a| a.rsplit_once('@'))
        .map(|(_, d)| d.to_ascii_lowercase())
        .map(|d| d.strip_prefix("www.").map_or(d.clone(), ToOwned::to_owned))
        .collect();
    set.into_iter().collect()
}
