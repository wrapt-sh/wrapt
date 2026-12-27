//! Signed blob URLs (plan D4): HMAC-SHA-256 over a length-prefixed canonical string, and the
//! create-once signing key file.

use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::paths::hex;

type HmacSha256 = Hmac<Sha256>;

const KEY_FILE: &str = ".signing-key";
const VERSION: &str = "workplace-blob-v1";

/// What a signed URL authorises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlobClaims<'a> {
    /// `get`, `put` or `part`.
    pub op: &'a str,
    pub bucket: &'a str,
    pub key: &'a str,
    /// The signed `Content-Type` response header of a `get`.
    pub ct: Option<&'a str>,
    /// The signed `Content-Disposition` response header of a `get`.
    pub cd: Option<&'a str>,
    pub upload_id: Option<&'a str>,
    pub part: Option<u32>,
}

fn push_field(out: &mut Vec<u8>, field: &[u8]) {
    out.extend_from_slice(&(field.len() as u64).to_be_bytes());
    out.extend_from_slice(field);
}

fn canonical(claims: &BlobClaims<'_>, exp: i64) -> Vec<u8> {
    let part = claims.part.map(|p| p.to_string()).unwrap_or_default();
    let mut out = Vec::new();
    for field in [
        VERSION,
        claims.op,
        claims.bucket,
        claims.key,
        &exp.to_string(),
        claims.ct.unwrap_or(""),
        claims.cd.unwrap_or(""),
        claims.upload_id.unwrap_or(""),
        &part,
    ] {
        push_field(&mut out, field.as_bytes());
    }
    out
}

/// Signs and verifies blob URLs with one key.
#[derive(Clone)]
pub(crate) struct Signer {
    key: Vec<u8>,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Signer(..)")
    }
}

impl Signer {
    pub(crate) fn new(key: &[u8]) -> Self {
        Self { key: key.to_vec() }
    }

    #[allow(clippy::expect_used)] // HMAC accepts a key of any length; this cannot fail.
    fn mac(&self, claims: &BlobClaims<'_>, exp: i64) -> HmacSha256 {
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC takes any key length");
        mac.update(&canonical(claims, exp));
        mac
    }

    /// The `sig` query value for `claims` valid until `exp` (Unix seconds).
    pub(crate) fn sign(&self, claims: &BlobClaims<'_>, exp: i64) -> String {
        URL_SAFE_NO_PAD.encode(self.mac(claims, exp).finalize().into_bytes())
    }

    /// Whether `sig` signs `claims` and `exp` is not before `now` (Unix seconds). Constant-time
    /// comparison.
    pub(crate) fn verify(&self, claims: &BlobClaims<'_>, exp: i64, sig: &str, now: i64) -> bool {
        if now > exp {
            return false;
        }
        let Ok(raw) = URL_SAFE_NO_PAD.decode(sig) else {
            return false;
        };
        self.mac(claims, exp).verify_slice(&raw).is_ok()
    }
}

/// Reads `<dir>/.signing-key`, creating it when missing (create-once: a complete temp file is
/// published with `hard_link`, so a concurrent starter either wins or reads the winner's key).
/// The key text is 64 hex characters; it is never logged.
///
/// # Errors
/// An I/O error, or `InvalidData` when the file holds fewer than 32 characters.
pub(crate) fn load_or_create_key(dir: &Path) -> io::Result<Vec<u8>> {
    let target = dir.join(KEY_FILE);
    if let Ok(key) = read_key(&target) {
        return Ok(key);
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    let tmp = dir.join(format!(".signing-key.{}.tmp", uuid::Uuid::new_v4()));
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(hex(&bytes).as_bytes())?;
        file.sync_all()?;
    }
    let published = std::fs::hard_link(&tmp, &target);
    let _ = std::fs::remove_file(&tmp);
    match published {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    read_key(&target)
}

fn read_key(path: &Path) -> io::Result<Vec<u8>> {
    let text = std::fs::read_to_string(path)?;
    let text = text.trim();
    if text.len() < 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the signing key file is too short",
        ));
    }
    Ok(text.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::{Arc, Barrier};

    use super::*;

    const EXP: i64 = 1_800_000_000;

    fn base() -> BlobClaims<'static> {
        BlobClaims {
            op: "get",
            bucket: "wp-files",
            key: "incoming/a/b.png",
            ct: Some("image/png"),
            cd: Some("inline"),
            upload_id: Some("u-1"),
            part: Some(3),
        }
    }

    fn signer() -> Signer {
        Signer::new(b"0123456789abcdef0123456789abcdef")
    }

    #[test]
    fn a_signed_url_verifies_until_exp() {
        let s = signer();
        let sig = s.sign(&base(), EXP);
        assert!(s.verify(&base(), EXP, &sig, EXP - 100));
        assert!(s.verify(&base(), EXP, &sig, EXP));
        assert!(!s.verify(&base(), EXP, &sig, EXP + 1), "1 s past exp");
        assert!(!s.verify(&base(), EXP, "", EXP - 1));
        assert!(!s.verify(&base(), EXP, "not base64!", EXP - 1));
    }

    #[test]
    fn every_field_is_bound() {
        let s = signer();
        let sig = s.sign(&base(), EXP);
        let ok = |c: BlobClaims<'_>, exp: i64| s.verify(&c, exp, &sig, EXP - 1);
        assert!(ok(base(), EXP));
        assert!(!ok(
            BlobClaims {
                op: "put",
                ..base()
            },
            EXP
        ));
        assert!(!ok(
            BlobClaims {
                bucket: "other",
                ..base()
            },
            EXP
        ));
        assert!(!ok(
            BlobClaims {
                key: "incoming/a/c.png",
                ..base()
            },
            EXP
        ));
        assert!(!ok(base(), EXP + 1));
        assert!(!ok(
            BlobClaims {
                ct: Some("text/html"),
                ..base()
            },
            EXP
        ));
        assert!(!ok(BlobClaims { ct: None, ..base() }, EXP));
        assert!(!ok(
            BlobClaims {
                cd: Some("attachment"),
                ..base()
            },
            EXP
        ));
        assert!(!ok(
            BlobClaims {
                upload_id: Some("u-2"),
                ..base()
            },
            EXP
        ));
        assert!(!ok(
            BlobClaims {
                part: Some(4),
                ..base()
            },
            EXP
        ));
        assert!(!ok(
            BlobClaims {
                part: None,
                ..base()
            },
            EXP
        ));
        let other = Signer::new(b"ffffffffffffffffffffffffffffffff");
        assert!(!other.verify(&base(), EXP, &sig, EXP - 1));
    }

    #[test]
    fn length_prefixes_stop_fields_sliding() {
        let s = signer();
        let a = BlobClaims {
            bucket: "ab",
            key: "c",
            ..base()
        };
        let b = BlobClaims {
            bucket: "a",
            key: "bc",
            ..base()
        };
        let sig = s.sign(&a, EXP);
        assert!(!s.verify(&b, EXP, &sig, EXP - 1));
        let c = BlobClaims {
            ct: Some("x|y"),
            cd: None,
            ..base()
        };
        let d = BlobClaims {
            ct: Some("x"),
            cd: Some("y"),
            ..base()
        };
        assert!(!s.verify(&d, EXP, &s.sign(&c, EXP), EXP - 1));
    }

    #[test]
    fn the_key_file_is_private_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create_key(dir.path()).unwrap();
        let mode = std::fs::metadata(dir.path().join(".signing-key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(first.len() >= 32);
        assert_eq!(load_or_create_key(dir.path()).unwrap(), first);
        let leftovers = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(leftovers, 1, "no temp file stays");
    }

    #[test]
    fn a_short_key_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".signing-key"), "short").unwrap();
        assert!(load_or_create_key(dir.path()).is_err());
    }

    #[test]
    fn concurrent_first_start_ends_with_one_key() {
        for _ in 0..5 {
            let dir = tempfile::tempdir().unwrap();
            let barrier = Arc::new(Barrier::new(16));
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    let (b, p) = (barrier.clone(), dir.path().to_owned());
                    std::thread::spawn(move || {
                        b.wait();
                        Signer::new(&load_or_create_key(&p).unwrap())
                    })
                })
                .collect();
            let signers: Vec<Signer> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            let sig = signers[0].sign(&base(), EXP);
            for s in &signers {
                assert!(s.verify(&base(), EXP, &sig, EXP - 1));
            }
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }
}
