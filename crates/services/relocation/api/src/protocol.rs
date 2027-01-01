//! The messages of the move protocol `wrapt-move.v1` (plan D3). Binary values travel as
//! unpadded base64url text, hashes and check values as lowercase hex. Every name carries its
//! protocol version so a later protocol can add messages beside these.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::state::{ReceiveState, Step};

/// Header: the receive a request belongs to.
pub const HEADER_RECEIVE: &str = "X-Wrapt-Move-Receive";
/// Header: the sequence number of a write.
pub const HEADER_SEQ: &str = "X-Wrapt-Move-Seq";
/// Header: the MAC of a request (hex).
pub const HEADER_MAC: &str = "X-Wrapt-Move-Mac";
/// Header: the fresh nonce of a read (unpadded base64url, 16 bytes).
pub const HEADER_NONCE: &str = "X-Wrapt-Move-Nonce";
/// Header of an answer: the MAC of the answer (hex).
pub const HEADER_ANSWER_MAC: &str = "X-Wrapt-Move-Answer-Mac";

/// A file-configured sign-in provider of a server: never a secret (plan D7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileProviderV1 {
    /// `google` or `oidc`.
    pub kind: String,
    /// The provider's slug.
    pub slug: String,
    /// The issuer.
    pub issuer: String,
    /// The client id.
    pub client_id: String,
}

/// The configuration-level sign-in settings of the target (plan D7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInSettingsV1 {
    /// `[identity.password] enabled`.
    pub password: bool,
    /// `[identity.passkey] enabled`.
    pub passkey: bool,
    /// `[identity.magic_link]` is on.
    pub magic_link: bool,
}

/// Which way runners work with the target (OV4g, plan D5): `runner_dials` when the target runs
/// the runner link hub at a stable address, else `wrapt_dials`. Part of the MAC'd hello answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerLinksV1 {
    /// `runner_dials` or `wrapt_dials`.
    pub direction: String,
    /// The address runners dial (`runner_dials`): the target's `[threads.pairing] core_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

impl RunnerLinksV1 {
    /// The direction runners dial the target in.
    pub const RUNNER_DIALS: &'static str = "runner_dials";
    /// The direction the target dials runners in.
    pub const WRAPT_DIALS: &'static str = "wrapt_dials";

    /// Whether the target accepts runner connections.
    #[must_use]
    pub fn runners_dial(&self) -> bool {
        self.direction == Self::RUNNER_DIALS
    }
}

/// The computer that the target runs on. Part of the MAC'd hello answer: a source with plugins
/// that are programs of their own picks the packages it sends by it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerV1 {
    /// The platform programs are built for there, as a Rust target triple.
    pub platform: String,
    /// The major version of the contract between its Wrapt and a plugin's program.
    pub protocol: u32,
    /// The disk where it keeps plugins, when it can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugins: Option<DiskV1>,
    /// The disk where it keeps files. An object store does not tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<DiskV1>,
    /// The disk of its database, when its Wrapt runs the database itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<DiskV1>,
}

/// A disk of the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskV1 {
    /// The same for everything that lies on one disk.
    pub id: u64,
    /// What it has free, in bytes.
    pub free: u64,
}

/// What the connect step keeps of the target's authenticated hello answer, for the checks that
/// run before the move starts (plan D7): its file-configured providers and sign-in settings.
/// Stored on the attempt; nothing in it is secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetFactsV1 {
    /// The target's file-configured sign-in providers.
    pub file_providers: Vec<FileProviderV1>,
    /// The target's sign-in settings.
    pub sign_in: SignInSettingsV1,
    /// The way runners work with the target; a target that does not say counts as
    /// `wrapt_dials` (it does not accept runner connections).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_links: Option<RunnerLinksV1>,
    /// Its computer; a target that does not say takes no plugin that is a program of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<ComputerV1>,
}

/// `POST /api/move/v1/hello` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloRequestV1 {
    /// [`crate::PROTOCOL`].
    pub proto: String,
    /// `HMAC(K, "code-id")[..8]`, hex.
    pub code_id: String,
    /// 16 random bytes.
    pub source_nonce: String,
    /// The source's ephemeral X25519 public key.
    pub source_eph_pub: String,
    /// The source's public origin.
    pub source_origin: String,
    /// The source's release.
    pub source_release: String,
    /// The highest migration version of each schema the source has.
    pub migrations_max: BTreeMap<String, i64>,
    /// The source's `files.bucket_prefix` (the target must use the same, plan D4).
    pub bucket_prefix: String,
    /// What this source understands beyond the first protocol (OV4g): the target adds an answer
    /// field only for a feature listed here, so an older source gets exactly the answer it knows.
    /// The request body is part of the transcript, so the list is covered by the MACs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}

/// The hello feature that asks the target to state its runner direction.
pub const FEATURE_RUNNER_LINKS: &str = "runner_links";

/// The hello feature that asks the target about its computer ([`HelloResponseV1::computer`]).
pub const FEATURE_COMPUTER: &str = "computer";

/// The hello feature that says the source proves its setup code in `claim`
/// ([`ClaimRequestV1::proof`]). A current target refuses a hello without it (`source_older`):
/// the handshake key is the setup token's hash, which a server a move creates gets through
/// published values, so the key alone must never be enough to claim.
pub const FEATURE_SOURCE_PROOF: &str = "source_proof";

/// The hello feature that asks the target to sign the transcript with its target key
/// ([`HelloResponseV1::target_key`]). A source lists it when it must check the fingerprint the
/// new server printed (a server on the home network, ADR-0125 R1); a target that does not
/// answer with a key is refused by that source.
pub const FEATURE_TARGET_KEY: &str = "target_key";

/// The target's key for this move code and its signature of the hello transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetKeyV1 {
    /// The Ed25519 public key (32 bytes, unpadded base64url). Covered by the answer's MAC.
    pub public: String,
    /// Ed25519 over `framed("wrapt-move.v1/target-key-sig", transcript_hash)` (64 bytes,
    /// unpadded base64url). Outside the transcript: it signs it.
    pub signature: String,
}

/// `POST /api/move/v1/hello` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloResponseV1 {
    /// The receive this session will be.
    pub receive_id: String,
    /// 16 random bytes.
    pub target_nonce: String,
    /// The target's ephemeral X25519 public key.
    pub target_eph_pub: String,
    /// The target's public origin (pinned by the source).
    pub target_origin: String,
    /// The target's release.
    pub target_release: String,
    /// The target's file-configured sign-in providers.
    pub file_providers: Vec<FileProviderV1>,
    /// The target's sign-in settings.
    pub sign_in: SignInSettingsV1,
    /// Always true in an answer: a target that is not fresh refuses.
    pub fresh: bool,
    /// The way runners work with the target (OV4g). Covered by the MAC when present; an answer
    /// without it is exactly what an earlier target sends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_links: Option<RunnerLinksV1>,
    /// The target's computer, only for a source that listed [`FEATURE_COMPUTER`]. Covered by the
    /// MAC when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<ComputerV1>,
    /// The target key and its signature, only for a source that listed
    /// [`FEATURE_TARGET_KEY`]: an answer without it is exactly what an earlier target sends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_key: Option<TargetKeyV1>,
    /// `HMAC(K, "hello-t" || transcript)`, hex.
    pub mac_t: String,
}

/// `POST /api/move/v1/claim` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimRequestV1 {
    /// The receive.
    pub receive_id: String,
    /// `HMAC(k_confirm, "claim-s" || transcript_hash)`, hex.
    pub mac_s: String,
    /// The source's proof of the setup code, sealed under `k_wrap` and bound to the transcript
    /// (unpadded base64url): the code itself, or a move key's public key and its signature of the
    /// transcript. Required by a current target for a new claim (`bad_proof` without it); an
    /// earlier target ignores it. Not needed to repeat a claim whose answer was lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
}

/// `POST /api/move/v1/claim` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimResponseV1 {
    /// `HMAC(k_confirm, "claim-t" || transcript_hash)`, hex.
    pub mac_t: String,
}

/// A failure as the target reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureV1 {
    /// The step that failed.
    pub step: Step,
    /// The reason code (`FailureReason`).
    pub reason: String,
    /// Redacted detail, at most 2 KiB.
    pub detail: String,
}

/// `GET /api/move/v1/receives/{id}` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiveStatusV1 {
    /// The receive.
    pub receive_id: String,
    /// Its state.
    pub state: ReceiveState,
    /// The bundle it was told about, if any.
    pub bundle_id: Option<String>,
    /// How many parts it holds.
    pub parts_received: u32,
    /// How many parts the bundle has.
    pub part_count: Option<u32>,
    /// The failure, when `state` is `failed`.
    pub failure: Option<FailureV1>,
    /// `HMAC(k_confirm, "ready" || bundle_id || SHA-256(manifest))`, hex, once `ready`.
    pub ready_mac: Option<String>,
    /// The target's sign-in configuration as it is now (plan D10): the source
    /// re-evaluates the sign-in check against it at the switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_facts: Option<TargetFactsV1>,
}

/// `POST …/bundles` request (begin).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeginBundleRequestV1 {
    /// The bundle id (UUID text).
    pub bundle_id: String,
    /// How many parts the bundle has.
    pub part_count: u32,
    /// The data key wrapped under `k_wrap`: nonce then ciphertext, base64url.
    pub wrapped_dk: String,
}

/// `POST …/bundles` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeginBundleResponseV1 {
    /// The bundle id.
    pub bundle_id: String,
    /// The indexes of the parts the target already holds (a resume sends only the others).
    pub have: Vec<u32>,
}

/// `PUT …/parts/{n}` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartResponseV1 {
    /// The part.
    pub index: u32,
    /// How many parts the target holds now.
    pub parts_received: u32,
}

/// `POST …/bundles/{id}:finish` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishBundleRequestV1 {
    /// The number of parts, again.
    pub part_count: u32,
}

/// What a discard leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscardThen {
    /// Back to `claimed`, same session.
    Retry,
    /// Released: a fresh instance again.
    Release,
}

/// `POST receives/{id}:discard` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardRequestV1 {
    /// What follows the discard.
    pub then: DiscardThen,
}

/// `POST receives/{id}:commit` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRequestV1 {
    /// The bundle being committed.
    pub bundle_id: String,
    /// The `ready_mac` the source verified.
    pub ready_mac: String,
}

/// The answer of `:commit`, `:discard` and `:abort`: the receive's state afterwards (MAC'd).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateResponseV1 {
    /// The state the receive is in after the call.
    pub state: ReceiveState,
}

/// `POST receives/{id}/provider-tests` request: the state of a provider test the target will
/// finish (plan D7). The PKCE verifier is secret, so it travels encrypted under `k_wrap`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderTestRequestV1 {
    /// The file-configured provider's slug on the target.
    pub provider_slug: String,
    /// The OIDC `state` of the test.
    pub state: String,
    /// The PKCE verifier, encrypted under `k_wrap` (nonce then ciphertext, base64url).
    pub sealed_verifier: String,
}

/// What a provider test found, as the target reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderTestResultV1 {
    /// The `state` of the test.
    pub state: String,
    /// `pending`, `passed` or `failed`.
    pub status: String,
    /// Why it failed, redacted.
    pub detail: Option<String>,
}

/// One one-time link (plan D7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkV1 {
    /// The person.
    pub user_id: String,
    /// The link, with the target's origin.
    pub url: String,
    /// When it stops working (RFC 3339).
    pub expires_at: String,
}

/// `POST receives/{id}/links:issue` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinksIssueRequestV1 {
    /// Revoke the current links and issue new ones.
    pub refresh: bool,
}

/// `POST receives/{id}/links:issue` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinksIssueResponseV1 {
    /// A JSON list of [`LinkV1`], encrypted under `k_wrap` (nonce then ciphertext, base64url).
    pub sealed_links: String,
    /// When the earliest of the links stops working (RFC 3339), in the clear: the source shows
    /// the deadline without opening anything.
    #[serde(default)]
    pub valid_until: Option<String>,
}

/// The refusal of a sequenced write that is not the next one (plan D3 step 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceConflictV1 {
    /// The number of the last write the target applied.
    pub last: u64,
    /// The hash of that write's request (hex), so the source can tell whether it is its own.
    pub last_hash: String,
}

/// `GET /api/move/v1/status` answer (anonymous): the phase only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicStatusV1 {
    /// The receive's state, when there is one.
    pub state: Option<ReceiveState>,
}

/// The body of a refusal: a stable code (`target_not_fresh`, `unknown_code`, `target_older`,
/// `source_older`, `bucket_prefix_mismatch`, `bad_mac`, `bad_proof`, `sequence_conflict`,
/// `not_ready`, `aborted`, `discarded`, `committed`, ...) and a short redacted sentence. A refusal of an authenticated
/// request is MAC'd like any answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolErrorV1 {
    /// The code.
    pub error: String,
    /// A short sentence for the operator; never a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The bytes of the setup code's `code_id` and the paths of the protocol, shared by both sides.
pub const BASE_PATH: &str = "/api/move/v1";

/// The route a computer dials on the server it receives a move from (OV4g plan D8, the way back):
/// `GET` with `Upgrade: wrapt-move`; the server then speaks this protocol as the client over the
/// upgraded connection.
pub const REVERSE_PATH: &str = "/api/move/v1/reverse";
/// The `Upgrade` token of the reverse connection.
pub const REVERSE_UPGRADE: &str = "wrapt-move";
/// Header of the reverse dial: the rendezvous (unpadded base64url, 32 bytes), `HMAC(K, "wrapt-move.v1
/// reverse")` for the setup key `K` of the computer's setup code.
pub const HEADER_REVERSE_RENDEZVOUS: &str = "Wrapt-Move-Rendezvous";
