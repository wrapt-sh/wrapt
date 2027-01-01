//! Route templates of the internal sandbox API. Templates use axum's `{name}` syntax and are
//! relative to [`PREFIX`]; [`full`] prepends it. The `fn`s fill the parameters.

/// Where the internal routes are mounted on the sandbox listener.
pub const PREFIX: &str = "/api/internal";

/// `GET` the sandboxes whose desired state differs from their state (long poll).
pub const COMMANDS: &str = "/sandbox/commands";
/// `GET` the profile a control plane serves; `POST` `<name>:announce` (the segment is the whole
/// `{name}`, as for the other action routes) to announce its provider (OS4b), `<name>:rebind` or
/// `<name>:release`.
pub const RUNNER: &str = "/sandbox/runners/{name}";
/// `GET` the value of a `store:NAME` secret a profile references (OS4b-4); `{secret}` is the NAME.
/// `?owner=<id>` is the controller's lease owner; `404` unless the profile references
/// `store:{secret}`, `409 runner_owned` while another owner holds the profile's lease.
pub const RUNNER_SECRET: &str = "/sandbox/runners/{name}/secrets/{secret}";
/// `GET` one sandbox as a command (generation, desired and observed state, refs, machine; no
/// binding), answered even when the sandbox is converged: the reconciler re-adopts or reaps
/// machines after a restart.
pub const SANDBOX: &str = "/sandbox/{id}";
/// `POST` a state transition report.
pub const STATE: &str = "/sandbox/{id}/state";
/// `POST` provisioning step reports.
pub const STEPS: &str = "/sandbox/{id}/steps";
/// `GET` the thread binding (`/run/wrapt/thread.json`).
pub const BINDING: &str = "/sandbox/{id}/binding";
/// `POST` the repo configuration read after cloning.
pub const REPO_CONFIG: &str = "/sandbox/{id}/repo-config";
/// `GET` the leased seat credential.
pub const SEAT: &str = "/sandbox/{id}/seat";
/// `GET` the agent token and the credentials the thread may use (memory or tmpfs only).
pub const CREDENTIALS: &str = "/sandbox/{id}/credentials";
/// `GET` the files of one library skill version the thread pinned (ADR-0094).
pub const SKILL: &str = "/sandbox/{id}/skills/{name}/{version}";
/// `GET` the files of one skill of a plugin harness the thread pinned (PL6).
pub const HARNESS_SKILL: &str = "/sandbox/{id}/harness-skills/{plugin}/{version}/{name}";
/// `POST` a refreshed credential (Codex `auth.json`); `{id}` is the credential id.
pub const WRITE_BACK: &str = "/sandbox/credentials/{id}:writeBack";
/// `POST` a batch of normalized events.
pub const EVENTS: &str = "/sandbox/{id}/events";
/// `GET` driver commands (long poll).
pub const DRIVER_COMMANDS: &str = "/sandbox/{id}/driver-commands";
/// `POST` the acknowledgement of one driver command; `{seq}` is its sequence number.
pub const DRIVER_COMMAND_ACK: &str = "/sandbox/{id}/driver-commands/{seq}:ack";
/// `POST` a seat limit signal or window report.
pub const LIMITS: &str = "/sandbox/{id}/limits";
/// `POST` one complete gzip session file, or `GET` the latest archive by `session_id`.
pub const SESSION_ARCHIVE: &str = "/sandbox/{id}/session-archive";

/// `GET` the bytes of a file a message of the thread names (threads-composer TC6). Served
/// **outside** the control-plane guard: the caller is the thread's own agent token (bound to this
/// sandbox, `x-wrapt-sandbox`), not a service account. Not in [`ALL`] (that is the guarded set).
pub const FILE: &str = "/sandbox/{id}/files/{file_id}";

/// `POST` `{sandbox, machine}` for the client key and certificate of a sandbox's tunnel, signed
/// by the core's tunnel CA (OV4c D9). `Cache-Control: no-store`; the answer is never kept by the
/// idempotency layer.
pub const TUNNEL_IDENTITIES: &str = "/sandbox/v1/tunnel-identities";

/// Every template, for router construction and tests.
pub const ALL: &[&str] = &[
    COMMANDS,
    RUNNER,
    RUNNER_SECRET,
    SANDBOX,
    STATE,
    STEPS,
    BINDING,
    REPO_CONFIG,
    SEAT,
    CREDENTIALS,
    SKILL,
    HARNESS_SKILL,
    WRITE_BACK,
    EVENTS,
    DRIVER_COMMANDS,
    DRIVER_COMMAND_ACK,
    LIMITS,
    SESSION_ARCHIVE,
    TUNNEL_IDENTITIES,
];

/// The template with [`PREFIX`] in front.
#[must_use]
pub fn full(template: &str) -> String {
    format!("{PREFIX}{template}")
}

fn fill(template: &str, id: &str) -> String {
    template.replace("{id}", id)
}

/// `/sandbox/{id}` for a sandbox.
#[must_use]
pub fn sandbox(sandbox: &str) -> String {
    fill(SANDBOX, sandbox)
}
/// `/sandbox/{id}/state` for a sandbox.
#[must_use]
pub fn state(sandbox: &str) -> String {
    fill(STATE, sandbox)
}
/// `/sandbox/runners/{name}/secrets/{secret}` for a profile and a secret name.
#[must_use]
pub fn runner_secret(profile: &str, secret: &str) -> String {
    RUNNER_SECRET
        .replace("{name}", &segment(profile))
        .replace("{secret}", &segment(secret))
}
/// `/sandbox/{id}/steps` for a sandbox.
#[must_use]
pub fn steps(sandbox: &str) -> String {
    fill(STEPS, sandbox)
}
/// `/sandbox/{id}/binding` for a sandbox.
#[must_use]
pub fn binding(sandbox: &str) -> String {
    fill(BINDING, sandbox)
}
/// `/sandbox/{id}/repo-config` for a sandbox.
#[must_use]
pub fn repo_config(sandbox: &str) -> String {
    fill(REPO_CONFIG, sandbox)
}
/// `/sandbox/{id}/seat` for a sandbox.
#[must_use]
pub fn seat(sandbox: &str) -> String {
    fill(SEAT, sandbox)
}
/// `/sandbox/{id}/credentials` for a sandbox.
#[must_use]
pub fn credentials(sandbox: &str) -> String {
    fill(CREDENTIALS, sandbox)
}
/// Percent-encodes everything but RFC 3986 unreserved bytes, so a value stays one path segment.
fn segment(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}
/// `/sandbox/{id}/skills/{name}/{version}` for a sandbox, skill name and version.
#[must_use]
pub fn skill(sandbox: &str, name: &str, version: i32) -> String {
    fill(SKILL, sandbox)
        .replace("{name}", &segment(name))
        .replace("{version}", &version.to_string())
}
/// `/sandbox/{id}/harness-skills/{plugin}/{version}/{name}` for a sandbox, plugin id, plugin
/// version and skill name.
#[must_use]
pub fn harness_skill(sandbox: &str, plugin: &str, version: &str, name: &str) -> String {
    fill(HARNESS_SKILL, sandbox)
        .replace("{plugin}", &segment(plugin))
        .replace("{version}", &segment(version))
        .replace("{name}", &segment(name))
}
/// `/sandbox/credentials/{id}:writeBack` for a credential id.
#[must_use]
pub fn write_back(credential_id: &str) -> String {
    fill(WRITE_BACK, credential_id)
}
/// `/sandbox/{id}/events` for a sandbox.
#[must_use]
pub fn events(sandbox: &str) -> String {
    fill(EVENTS, sandbox)
}
/// `/sandbox/{id}/files/{file_id}` for a sandbox and a file id.
#[must_use]
pub fn file(sandbox: &str, file_id: &str) -> String {
    fill(FILE, sandbox).replace("{file_id}", file_id)
}
/// `/sandbox/{id}/driver-commands` for a sandbox.
#[must_use]
pub fn driver_commands(sandbox: &str) -> String {
    fill(DRIVER_COMMANDS, sandbox)
}
/// `/sandbox/{id}/driver-commands/{seq}:ack` for a sandbox and command.
#[must_use]
pub fn driver_command_ack(sandbox: &str, seq: u64) -> String {
    fill(DRIVER_COMMAND_ACK, sandbox).replace("{seq}", &seq.to_string())
}
/// `/sandbox/{id}/limits` for a sandbox.
#[must_use]
pub fn limits(sandbox: &str) -> String {
    fill(LIMITS, sandbox)
}

/// `/sandbox/{id}/session-archive` for a sandbox (both upload and restore).
#[must_use]
pub fn session_archive(sandbox: &str) -> String {
    fill(SESSION_ARCHIVE, sandbox)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_path_encodes_the_name_as_one_segment() {
        assert_eq!(
            skill("sb-1", "release-notes", 3),
            "/sandbox/sb-1/skills/release-notes/3"
        );
        let p = skill("sb-1", "../../th-2/skills/private-runbook", 1);
        assert_eq!(p.matches('/').count(), 5, "{p}");
        assert!(!p.contains(".."), "{p}");
        assert!(p.starts_with("/sandbox/sb-1/skills/"), "{p}");
    }
}
