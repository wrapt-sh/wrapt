//! What the two sides of the move protocol compute the same way: the paths, the request hash a
//! sequenced write is recorded by, and the transcript of the hello exchange (plan D3).

use wrapt_relocation_api::protocol::{
    BASE_PATH, ComputerV1, FileProviderV1, HelloResponseV1, RunnerLinksV1, SignInSettingsV1,
};

use crate::crypto::{CryptoError, HelloTranscript, b64_decode, sha256};

/// `POST /api/move/v1/hello`.
#[must_use]
pub fn hello_path() -> String {
    format!("{BASE_PATH}/hello")
}

/// `POST /api/move/v1/claim`.
#[must_use]
pub fn claim_path() -> String {
    format!("{BASE_PATH}/claim")
}

/// `GET /api/move/v1/status`.
#[must_use]
pub fn status_path() -> String {
    format!("{BASE_PATH}/status")
}

/// `/api/move/v1/receives/{id}`, with `suffix` appended as given (`:commit`, `/bundles`, ...).
#[must_use]
pub fn receive_path(receive_id: &str, suffix: &str) -> String {
    format!("{BASE_PATH}/receives/{receive_id}{suffix}")
}

/// The part upload path.
#[must_use]
pub fn part_path(receive_id: &str, bundle_id: &str, index: u32) -> String {
    receive_path(receive_id, &format!("/bundles/{bundle_id}/parts/{index}"))
}

/// The key of a staged part in the move bucket: `receives/<id>/bundles/<bundle_id>/<i>`.
#[must_use]
pub fn part_key(receive_id: &str, bundle_id: &str, index: u32) -> String {
    format!("receives/{receive_id}/bundles/{bundle_id}/{index}")
}

/// The prefix of everything staged for a receive.
#[must_use]
pub fn receive_prefix(receive_id: &str) -> String {
    format!("receives/{receive_id}/")
}

/// The hash a sequenced write is recorded by: the method, the path, the sequence number and the
/// body's hash. The source persists it before it sends; the target stores it with the answer.
#[must_use]
pub fn request_hash(method: &str, path: &str, n: u64, body: &[u8]) -> [u8; 32] {
    let mut framed = Vec::new();
    for part in [
        method.as_bytes(),
        path.as_bytes(),
        &n.to_be_bytes(),
        &sha256(body),
    ] {
        framed.extend_from_slice(&(part.len() as u64).to_be_bytes());
        framed.extend_from_slice(part);
    }
    sha256(&framed)
}

/// A digest of the parts of the hello answer the transcript cannot otherwise see.
///
/// `runner_links` and `computer` join the digested value only when the answer carries them, so the
/// digest of an answer without them is byte for byte what an earlier source computes and
/// verifies; an answer with one cannot be altered or stripped without the MAC failing at a
/// current source.
#[must_use]
pub fn hello_answer_digest(
    file_providers: &[FileProviderV1],
    sign_in: &SignInSettingsV1,
    fresh: bool,
    runner_links: Option<&RunnerLinksV1>,
    computer: Option<&ComputerV1>,
    target_key_public: Option<&str>,
) -> [u8; 32] {
    let mut value = serde_json::json!({
        "file_providers": file_providers,
        "sign_in": sign_in,
        "fresh": fresh,
    });
    if let Some(map) = value.as_object_mut() {
        if let Some(links) = runner_links {
            map.insert("runner_links".to_owned(), serde_json::json!(links));
        }
        if let Some(computer) = computer {
            map.insert("computer".to_owned(), serde_json::json!(computer));
        }
        // The target key's public key, not its signature (that signs the transcript).
        if let Some(public) = target_key_public {
            map.insert("target_key".to_owned(), serde_json::json!(public));
        }
    }
    sha256(value.to_string().as_bytes())
}

/// The transcript hash both sides derive from the hello request body as sent and the answer.
///
/// # Errors
/// [`CryptoError::Malformed`] for a field that is not base64.
pub fn hello_transcript_hash(
    request_body: &[u8],
    answer: &HelloResponseV1,
) -> Result<[u8; 32], CryptoError> {
    let nonce = b64_decode(&answer.target_nonce)?;
    let eph = b64_decode(&answer.target_eph_pub)?;
    let digest = hello_answer_digest(
        &answer.file_providers,
        &answer.sign_in,
        answer.fresh,
        answer.runner_links.as_ref(),
        answer.computer.as_ref(),
        answer.target_key.as_ref().map(|k| k.public.as_str()),
    );
    Ok(HelloTranscript {
        request_body,
        receive_id: &answer.receive_id,
        target_nonce: &nonce,
        target_eph_pub: &eph,
        target_origin: &answer.target_origin,
        target_release: &answer.target_release,
        answer_digest: &digest,
    }
    .hash())
}

/// The additional data the answer of `links:issue` is sealed with (bound to the receive).
#[must_use]
pub fn links_aad(receive_id: &str) -> Vec<u8> {
    format!("wrapt-move.v1/links/{receive_id}").into_bytes()
}

/// `POST receives/{id}/links:issue`.
#[must_use]
pub fn links_path(receive_id: &str) -> String {
    receive_path(receive_id, "/links:issue")
}

#[cfg(test)]
mod tests {
    use wrapt_relocation_api::protocol::DiskV1;

    use super::*;

    fn providers() -> Vec<FileProviderV1> {
        Vec::new()
    }

    fn signs() -> SignInSettingsV1 {
        SignInSettingsV1 {
            password: true,
            passkey: false,
            magic_link: false,
        }
    }

    #[test]
    fn the_digest_of_an_answer_without_runner_links_is_the_earlier_one() {
        // What a target before runner links computed: the same three keys, nothing else.
        let earlier = sha256(
            serde_json::json!({
                "file_providers": providers(),
                "sign_in": signs(),
                "fresh": true,
            })
            .to_string()
            .as_bytes(),
        );
        assert_eq!(
            hello_answer_digest(&providers(), &signs(), true, None, None, None),
            earlier
        );
    }

    #[test]
    fn the_target_key_is_covered_by_the_digest_and_its_absence_changes_nothing() {
        let none = hello_answer_digest(&providers(), &signs(), true, None, None, None);
        let one = hello_answer_digest(&providers(), &signs(), true, None, None, Some("a2V5LW9uZQ"));
        let two = hello_answer_digest(&providers(), &signs(), true, None, None, Some("a2V5LXR3bw"));
        assert!(
            none != one && none != two && one != two,
            "stripping or swapping the key breaks the MAC"
        );
    }

    #[test]
    fn runner_links_are_covered_by_the_digest() {
        let dials = RunnerLinksV1 {
            direction: "runner_dials".to_owned(),
            address: Some("https://wrapt.example".to_owned()),
        };
        let wrapt = RunnerLinksV1 {
            direction: "wrapt_dials".to_owned(),
            address: None,
        };
        let none = hello_answer_digest(&providers(), &signs(), true, None, None, None);
        let a = hello_answer_digest(&providers(), &signs(), true, Some(&dials), None, None);
        let b = hello_answer_digest(&providers(), &signs(), true, Some(&wrapt), None, None);
        assert!(
            none != a && none != b && a != b,
            "stripping or changing it breaks the MAC"
        );
    }

    #[test]
    fn what_the_target_says_about_its_computer_is_covered_by_the_digest() {
        let of = |platform: &str| ComputerV1 {
            platform: platform.to_owned(),
            protocol: 0,
            plugins: Some(DiskV1 { id: 1, free: 1 }),
            files: None,
            database: None,
        };
        let (mac, linux) = (of("aarch64-apple-darwin"), of("x86_64-unknown-linux-gnu"));
        let none = hello_answer_digest(&providers(), &signs(), true, None, None, None);
        let a = hello_answer_digest(&providers(), &signs(), true, None, Some(&mac), None);
        let b = hello_answer_digest(&providers(), &signs(), true, None, Some(&linux), None);
        assert!(none != a && none != b && a != b);
    }
}
