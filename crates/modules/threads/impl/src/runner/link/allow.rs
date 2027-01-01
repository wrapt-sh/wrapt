//! The path allow-list of a runner link's `Control` and `ThreadCore` streams (RS2 D4).
//!
//! A paired machine reaches only these routes of the sandbox listener over its link; everything
//! else gets the standard `404` before routing (the request carries `wrapt_http::OffPath`). The
//! raw path is matched segment by segment and never decoded or normalized, so a path the router
//! would read differently is refused, not admitted. A route added to the listener later is
//! refused until it is added here.

use axum::http::Method;
use uuid::Uuid;
use wrapt_runner_link::StreamKind;

use StreamKind::{Control, ThreadCore};

/// Every route a link may carry: stream kind, exact method, path template. `{sandbox}` is
/// `th-` and 1 to 18 digits, `{uuid}` a UUID, `{seq}` digits, any other `{x}` one non-empty
/// segment, and `{x}:action` a non-empty value followed by exactly `:action`.
pub(crate) const LINK_ALLOWED: &[(StreamKind, &str, &str)] = &[
    (Control, "POST", "/api/internal/runner-pairing/v1/status"),
    (Control, "GET", "/api/internal/console/ssh-ca"),
    (Control, "GET", "/api/internal/sandbox/commands"),
    (Control, "GET", "/api/internal/sandbox/runners/{name}"),
    (
        Control,
        "GET",
        "/api/internal/sandbox/runners/{name}/secrets/{secret}",
    ),
    (
        Control,
        "POST",
        "/api/internal/sandbox/runners/{name}:announce",
    ),
    (
        Control,
        "POST",
        "/api/internal/sandbox/runners/{name}:release",
    ),
    (
        Control,
        "POST",
        "/api/internal/sandbox/v1/tunnel-identities",
    ),
    (Control, "GET", "/api/internal/sandbox/{sandbox}"),
    (Control, "POST", "/api/internal/sandbox/{sandbox}/state"),
    (Control, "POST", "/api/internal/sandbox/{sandbox}/steps"),
    (Control, "GET", "/api/internal/sandbox/{sandbox}/binding"),
    (
        Control,
        "POST",
        "/api/internal/sandbox/{sandbox}/repo-config",
    ),
    (Control, "GET", "/api/internal/sandbox/{sandbox}/seat"),
    (
        Control,
        "GET",
        "/api/internal/sandbox/{sandbox}/credentials",
    ),
    (
        Control,
        "GET",
        "/api/internal/sandbox/{sandbox}/skills/{name}/{version}",
    ),
    (
        Control,
        "GET",
        "/api/internal/sandbox/{sandbox}/harness-skills/{plugin}/{version}/{name}",
    ),
    (
        Control,
        "GET",
        "/api/internal/sandbox/{sandbox}/driver-commands",
    ),
    (
        Control,
        "POST",
        "/api/internal/sandbox/{sandbox}/driver-commands/{seq}:ack",
    ),
    (Control, "POST", "/api/internal/sandbox/{sandbox}/events"),
    (Control, "POST", "/api/internal/sandbox/{sandbox}/limits"),
    (
        Control,
        "GET",
        "/api/internal/sandbox/{sandbox}/session-archive",
    ),
    (
        Control,
        "POST",
        "/api/internal/sandbox/{sandbox}/session-archive",
    ),
    (
        Control,
        "POST",
        "/api/internal/sandbox/credentials/{uuid}:writeBack",
    ),
    (ThreadCore, "POST", "/mcp"),
    (ThreadCore, "GET", "/mcp"),
    (ThreadCore, "DELETE", "/mcp"),
    (
        ThreadCore,
        "GET",
        "/api/internal/sandbox/{sandbox}/files/{uuid}",
    ),
];

/// Whether `method` on the raw `path` is on the list of `kind`.
pub(crate) fn allowed(kind: StreamKind, method: &Method, path: &str) -> bool {
    LINK_ALLOWED
        .iter()
        .any(|(k, m, template)| *k == kind && method.as_str() == *m && matches(template, path))
}

/// Whether `path` fits `template`, segment by segment.
fn matches(template: &str, path: &str) -> bool {
    let (Some(template), Some(path)) = (template.strip_prefix('/'), path.strip_prefix('/')) else {
        return false;
    };
    let mut want = template.split('/');
    let mut have = path.split('/');
    loop {
        match (want.next(), have.next()) {
            (None, None) => return true,
            (Some(w), Some(h)) if segment(w, h) => {}
            _ => return false,
        }
    }
}

fn segment(template: &str, value: &str) -> bool {
    if value.is_empty() || value == "." || value == ".." {
        return false;
    }
    let Some(rest) = template.strip_prefix('{') else {
        return template == value;
    };
    let Some((name, action)) = rest.split_once('}') else {
        return false;
    };
    let part = if action.is_empty() {
        value
    } else {
        match value.strip_suffix(action) {
            Some(part) => part,
            None => return false,
        }
    };
    !part.is_empty() && typed(name, part)
}

fn typed(name: &str, value: &str) -> bool {
    match name {
        "sandbox" => value.strip_prefix("th-").is_some_and(|digits| {
            (1..=18).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
        }),
        "uuid" => {
            matches!(value.len(), 32 | 36)
                && value.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                && Uuid::parse_str(value).is_ok()
        }
        "seq" => value.bytes().all(|b| b.is_ascii_digit()),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0194c0de-1111-7222-8333-444455556666";

    fn get(kind: StreamKind, path: &str) -> bool {
        allowed(kind, &Method::GET, path)
    }

    fn post(kind: StreamKind, path: &str) -> bool {
        allowed(kind, &Method::POST, path)
    }

    #[test]
    fn the_link_allow_list_is_exactly_this() {
        let expected: &[(StreamKind, &str, &str)] = &[
            (Control, "POST", "/api/internal/runner-pairing/v1/status"),
            (Control, "GET", "/api/internal/console/ssh-ca"),
            (Control, "GET", "/api/internal/sandbox/commands"),
            (Control, "GET", "/api/internal/sandbox/runners/{name}"),
            (
                Control,
                "GET",
                "/api/internal/sandbox/runners/{name}/secrets/{secret}",
            ),
            (
                Control,
                "POST",
                "/api/internal/sandbox/runners/{name}:announce",
            ),
            (
                Control,
                "POST",
                "/api/internal/sandbox/runners/{name}:release",
            ),
            (
                Control,
                "POST",
                "/api/internal/sandbox/v1/tunnel-identities",
            ),
            (Control, "GET", "/api/internal/sandbox/{sandbox}"),
            (Control, "POST", "/api/internal/sandbox/{sandbox}/state"),
            (Control, "POST", "/api/internal/sandbox/{sandbox}/steps"),
            (Control, "GET", "/api/internal/sandbox/{sandbox}/binding"),
            (
                Control,
                "POST",
                "/api/internal/sandbox/{sandbox}/repo-config",
            ),
            (Control, "GET", "/api/internal/sandbox/{sandbox}/seat"),
            (
                Control,
                "GET",
                "/api/internal/sandbox/{sandbox}/credentials",
            ),
            (
                Control,
                "GET",
                "/api/internal/sandbox/{sandbox}/skills/{name}/{version}",
            ),
            (
                Control,
                "GET",
                "/api/internal/sandbox/{sandbox}/harness-skills/{plugin}/{version}/{name}",
            ),
            (
                Control,
                "GET",
                "/api/internal/sandbox/{sandbox}/driver-commands",
            ),
            (
                Control,
                "POST",
                "/api/internal/sandbox/{sandbox}/driver-commands/{seq}:ack",
            ),
            (Control, "POST", "/api/internal/sandbox/{sandbox}/events"),
            (Control, "POST", "/api/internal/sandbox/{sandbox}/limits"),
            (
                Control,
                "GET",
                "/api/internal/sandbox/{sandbox}/session-archive",
            ),
            (
                Control,
                "POST",
                "/api/internal/sandbox/{sandbox}/session-archive",
            ),
            (
                Control,
                "POST",
                "/api/internal/sandbox/credentials/{uuid}:writeBack",
            ),
            (ThreadCore, "POST", "/mcp"),
            (ThreadCore, "GET", "/mcp"),
            (ThreadCore, "DELETE", "/mcp"),
            (
                ThreadCore,
                "GET",
                "/api/internal/sandbox/{sandbox}/files/{uuid}",
            ),
        ];
        assert_eq!(LINK_ALLOWED, expected);
        assert_eq!(LINK_ALLOWED.iter().filter(|e| e.0 == Control).count(), 24);
        assert_eq!(LINK_ALLOWED.iter().filter(|e| e.0 == ThreadCore).count(), 4);
    }

    /// A concrete path for a template.
    fn example(template: &str) -> String {
        template
            .replace("{sandbox}", "th-42")
            .replace("{uuid}", ID)
            .replace("{seq}", "7")
            .replace("{name}", "mac-1")
            .replace("{secret}", "token")
            .replace("{version}", "1.2.0")
            .replace("{plugin}", "claude-code")
    }

    #[test]
    fn every_template_matches_a_concrete_example_and_only_on_its_kind() {
        for (kind, method, template) in LINK_ALLOWED {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            let path = example(template);
            assert!(allowed(*kind, &method, &path), "{method} {path}");
            let other = if *kind == Control {
                ThreadCore
            } else {
                Control
            };
            assert!(
                !allowed(other, &method, &path),
                "{method} {path} on {other:?}"
            );
            assert!(!allowed(StreamKind::Console, &method, &path));
            assert!(!allowed(StreamKind::Agent, &method, &path));
        }
    }

    #[test]
    fn the_egress_directory_and_commands_never_pass_the_sandbox_placeholder() {
        assert!(!get(Control, "/api/internal/sandbox/egress"));
        assert!(!post(Control, "/api/internal/sandbox/egress/records"));
        assert!(!get(Control, "/api/internal/sandbox/th-1/session"));
        // `commands` is allowed through its own entry only.
        assert!(get(Control, "/api/internal/sandbox/commands"));
        assert!(!post(Control, "/api/internal/sandbox/commands"));
        assert!(!post(Control, "/api/internal/sandbox/commands/state"));
        assert!(!get(Control, "/api/internal/sandbox/commands/binding"));
    }

    #[test]
    fn other_routes_of_the_listener_are_refused() {
        assert!(!post(Control, "/api/internal/sandbox/runners/x:rebind"));
        assert!(!get(Control, "/api/internal/runner-link/v1"));
        assert!(!post(Control, "/api/internal/runner-pairing/v1/claim"));
        assert!(!get(Control, "/api/internal/tickets/jwks"));
        assert!(!get(ThreadCore, "/api/internal/tickets/jwks"));
        assert!(!get(Control, "/api/v1/threads"));
    }

    #[test]
    fn methods_are_exact() {
        assert!(!allowed(
            Control,
            &Method::HEAD,
            "/api/internal/sandbox/th-1"
        ));
        assert!(!allowed(
            Control,
            &Method::PUT,
            "/api/internal/sandbox/th-1"
        ));
        assert!(!allowed(
            Control,
            &Method::DELETE,
            "/api/internal/sandbox/th-1"
        ));
        assert!(!allowed(ThreadCore, &Method::PUT, "/mcp"));
        assert!(!allowed(ThreadCore, &Method::HEAD, "/mcp"));
    }

    #[test]
    fn the_raw_path_is_not_normalized() {
        for path in [
            "/api/internal/sandbox/th-1/",
            "/api/internal/sandbox/th-1/../th-2",
            "/api/internal/sandbox/../sandbox/th-1",
            "/api/internal/sandbox/./th-1",
            "/api/internal/sandbox/%74h-1",
            "/api/internal/sandbox//th-1",
            "//api/internal/sandbox/th-1",
            "/api/internal/sandbox/th-1?x=1",
            "api/internal/sandbox/th-1",
            "/",
            "",
        ] {
            assert!(!get(Control, path), "{path}");
        }
        assert!(!get(ThreadCore, "/mcp/"));
        assert!(!post(ThreadCore, "//mcp"));
        assert!(!post(ThreadCore, "/mcp/.."));
    }

    #[test]
    fn typed_placeholders_are_strict() {
        assert!(get(Control, "/api/internal/sandbox/th-1"));
        assert!(get(Control, "/api/internal/sandbox/th-123456789012345678"));
        assert!(!get(
            Control,
            "/api/internal/sandbox/th-1234567890123456789"
        ));
        assert!(!get(Control, "/api/internal/sandbox/th-"));
        assert!(!get(Control, "/api/internal/sandbox/th-1a"));
        assert!(!get(Control, "/api/internal/sandbox/TH-1"));
        assert!(!get(Control, "/api/internal/sandbox/1"));
        assert!(!get(Control, "/api/internal/sandbox/th--1"));
        assert!(!get(
            ThreadCore,
            "/api/internal/sandbox/th-1/files/not-a-uuid"
        ));
        assert!(get(
            ThreadCore,
            &format!("/api/internal/sandbox/th-1/files/{ID}")
        ));
        assert!(!post(
            Control,
            "/api/internal/sandbox/th-1/driver-commands/x:ack"
        ));
        assert!(!post(
            Control,
            "/api/internal/sandbox/th-1/driver-commands/:ack"
        ));
        assert!(!post(
            Control,
            "/api/internal/sandbox/th-1/driver-commands/1:ackx"
        ));
        assert!(post(
            Control,
            "/api/internal/sandbox/th-1/driver-commands/1:ack"
        ));
        assert!(post(
            Control,
            "/api/internal/sandbox/runners/mac-1:announce"
        ));
        assert!(!post(Control, "/api/internal/sandbox/runners/:announce"));
        assert!(!post(Control, "/api/internal/sandbox/runners/mac-1"));
        assert!(!post(
            Control,
            "/api/internal/sandbox/credentials/x:writeBack"
        ));
        assert!(post(
            Control,
            &format!("/api/internal/sandbox/credentials/{ID}:writeBack")
        ));
    }
}
