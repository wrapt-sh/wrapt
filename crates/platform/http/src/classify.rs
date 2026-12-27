//! The one place that says which requests are reads (plan D10, D15): idempotency and rate
//! limiting and the composition root's maintenance guard share it, so they agree about writes.

use axum::http::Method;

/// Whether a request is read-class: `GET`, `HEAD` and `OPTIONS`, and a `POST` to a `:query`,
/// `:resolve` or `:evaluate` route (identified by the public route template, `operation`;
/// `:evaluate` is the read-only experiment evaluation of analytics, plan DT4 D14).
///
/// `POST /api/v1/admin/auth-providers:test` (OS6g-3, the provider Test) is read-class as well: it
/// only reads public documents of an issuer, so a keyed retry runs it again and nothing is stored.
///
/// `POST /mcp` (exact path) is read-class too: the MCP transport carries reads and writes alike,
/// so the gateway charges each write tool call itself
/// ([`HttpContext::charge_agent_write`](crate::HttpContext::charge_agent_write)).
///
/// Read-class requests bypass idempotency entirely (their results are never cached) and count
/// as reads for the agent rate limits and the API maintenance guard. Every other request is
/// write-class. Pass the public matched route template, rather than the request URI.
#[must_use]
pub fn is_read_class(method: &Method, operation: &str) -> bool {
    match *method {
        Method::GET | Method::HEAD | Method::OPTIONS => true,
        Method::POST => {
            operation == "/mcp"
                || operation == "/api/v1/admin/auth-providers:test"
                || operation.ends_with(":query")
                || operation.ends_with(":resolve")
                || operation.ends_with(":evaluate")
        }
        _ => false,
    }
}

/// Whether idempotency skips a request for every caller: nothing is stored or replayed. True for
/// the credential-issuing route `POST /api/v1/auth/token` (its success response carries a secret)
/// and for every `POST` under `/auth/desktop/` (OS3g: the consent post returns a one-time code,
/// the token call a ticket and a token, the session call the session cookie), and for the
/// password-bearing routes (OS6a: `/auth/password/*` and `POST /api/v1/me/password:change`; OV1b:
/// `POST /api/v1/me/account:create`, which carries the new password and answers with a session
/// cookie; OS6d:
/// `/auth/signup/request`, `/auth/signup/confirm` and `/auth/invite/password`; OS6i:
/// `/auth/magic-link/request`, `/auth/magic-link/step-up` and `/auth/magic-link/confirm`, whose bodies
/// carry an address, a CSRF token and the one-time token; OS6c: every `POST`
/// under `/auth/setup/`, whose exchange carries the one-time setup token and whose admin post a
/// password; OS6h: every `POST` under `/auth/passkey/`, whose bodies carry a WebAuthn response and
/// whose answers set a session cookie; OS6j: `PATCH /api/v1/admin/mail`, which can carry the SMTP
/// password; a stored request digest of a password or token body must never exist).
#[must_use]
pub(crate) fn bypasses_idempotency(method: &Method, operation: &str) -> bool {
    // OS6j: the instance mail save carries the SMTP password, so no request digest may be stored.
    (*method == Method::PATCH && operation == "/api/v1/admin/mail")
        || *method == Method::POST
            && (operation == "/api/v1/auth/token"
                || operation == "/api/v1/me/password:change"
                || operation == "/api/v1/me/account:create"
                || operation.starts_with("/auth/desktop/")
                || operation.starts_with("/auth/password/")
                || operation.starts_with("/auth/passkey/")
                || operation.starts_with("/auth/setup/")
                || operation.starts_with("/auth/local/")
                || operation == "/auth/signup/request"
                || operation == "/auth/signup/confirm"
                || operation == "/auth/magic-link/request"
                || operation == "/auth/magic-link/step-up"
                || operation == "/auth/magic-link/confirm"
                || operation == "/auth/invite/password")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case(Method::GET, "/w", true)]
    #[case(Method::HEAD, "/w", true)]
    #[case(Method::OPTIONS, "/w", true)]
    #[case(Method::POST, "/api/v1/widgets:query", true)]
    #[case(Method::POST, "/api/v1/refs:resolve", true)]
    #[case(Method::POST, "/api/v1/analytics/experiments/{key}:evaluate", true)]
    #[case(Method::PATCH, "/api/v1/widgets/{key}:evaluate", false)]
    #[case(Method::POST, "/mcp", true)]
    #[case(Method::POST, "/api/v1/admin/auth-providers:test", true)]
    #[case(Method::PATCH, "/api/v1/admin/auth-providers:test", false)]
    #[case(Method::POST, "/api/v1/admin/auth-providers/{id}:test", false)]
    #[case(Method::GET, "/mcp", true)]
    #[case(Method::POST, "/mcp/extra", false)]
    #[case(Method::POST, "/api/v1/mcp", false)]
    #[case(Method::POST, "/api/v1/widgets", false)]
    #[case(Method::POST, "/api/v1/widgets/{key}:archive", false)]
    #[case(Method::POST, "/api/v1/comments/{id}:close", false)]
    #[case(Method::POST, "/api/v1/comments/{id}:reopen", false)]
    #[case(Method::PATCH, "/api/v1/widgets:query", false)]
    #[case(Method::DELETE, "/api/v1/widgets/{key}", false)]
    #[case(Method::GET, "/api/v1/campaigns/import/objects", true)]
    #[case(Method::POST, "/api/v1/campaigns/import/accounts/{id}:resync", false)]
    #[case(Method::PATCH, "/api/v1/campaigns/import/accounts/{id}", false)]
    #[case(Method::PATCH, "/api/v1/campaigns/import/objects/{id}", false)]
    fn classification(#[case] method: Method, #[case] operation: &str, #[case] read: bool) {
        assert_eq!(is_read_class(&method, operation), read);
    }

    #[rstest]
    #[case(Method::POST, "/api/v1/auth/token", true)]
    #[case(Method::GET, "/api/v1/auth/token", false)]
    #[case(Method::POST, "/api/v1/auth/token/extra", false)]
    #[case(Method::POST, "/api/v1/auth/logout", false)]
    #[case(Method::POST, "/api/v1/widgets", false)]
    #[case(Method::POST, "/mcp", false)]
    #[case(Method::POST, "/auth/desktop/authorize", true)]
    #[case(Method::POST, "/auth/desktop/token", true)]
    #[case(Method::POST, "/auth/desktop/session", true)]
    #[case(Method::POST, "/auth/desktop/anything/else", true)]
    #[case(Method::POST, "/auth/password/sign-in", true)]
    #[case(Method::POST, "/auth/password/step-up", true)]
    #[case(Method::POST, "/auth/password/reset", true)]
    #[case(Method::POST, "/auth/password/reset-request", true)]
    #[case(Method::POST, "/auth/signup/request", true)]
    #[case(Method::POST, "/auth/signup/confirm", true)]
    #[case(Method::POST, "/auth/invite/password", true)]
    #[case(Method::POST, "/auth/magic-link/request", true)]
    #[case(Method::POST, "/auth/magic-link/confirm", true)]
    #[case(Method::POST, "/auth/magic-link/step-up", true)]
    #[case(Method::GET, "/auth/magic-link/step-up", false)]
    #[case(Method::GET, "/auth/magic-link/confirm", false)]
    #[case(Method::POST, "/auth/magic-link/other", false)]
    #[case(Method::GET, "/auth/signup/confirm", false)]
    #[case(Method::POST, "/auth/signupx/confirm", false)]
    #[case(Method::POST, "/auth/invite/start", false)]
    #[case(Method::POST, "/api/v1/me/password:change", true)]
    #[case(Method::POST, "/api/v1/me/account:create", true)]
    #[case(Method::GET, "/api/v1/me/account:create", false)]
    #[case(Method::POST, "/api/v1/me/account", false)]
    #[case(Method::GET, "/api/v1/me/password", false)]
    #[case(Method::POST, "/auth/passwordx/sign-in", false)]
    #[case(Method::POST, "/auth/passkey/authenticate/start", true)]
    #[case(Method::POST, "/auth/passkey/authenticate/finish", true)]
    #[case(Method::POST, "/auth/passkey/register/finish", true)]
    #[case(Method::POST, "/auth/passkey/step-up/finish", true)]
    #[case(Method::GET, "/auth/passkey/authenticate/start", false)]
    #[case(Method::POST, "/auth/passkeyx/authenticate/start", false)]
    #[case(Method::GET, "/auth/desktop/authorize", false)]
    #[case(Method::POST, "/auth/desktop", false)]
    #[case(Method::POST, "/auth/desktopx/token", false)]
    #[case(Method::POST, "/auth/cli/authorize", false)]
    #[case(Method::POST, "/auth/setup/exchange", true)]
    #[case(Method::POST, "/auth/setup/admin", true)]
    #[case(Method::GET, "/auth/setup/exchange", false)]
    #[case(Method::POST, "/auth/setupx/admin", false)]
    #[case(Method::POST, "/auth/setup", false)]
    #[case(Method::POST, "/auth/setup/owner", true)]
    #[case(Method::POST, "/auth/local/sign-in", true)]
    #[case(Method::GET, "/auth/local/sign-in", false)]
    #[case(Method::POST, "/auth/localx/sign-in", false)]
    #[case(Method::POST, "/auth/local", false)]
    #[case(Method::PATCH, "/api/v1/admin/mail", true)]
    #[case(Method::POST, "/api/v1/admin/mail", false)]
    #[case(Method::PATCH, "/api/v1/admin/mail:test", false)]
    #[case(Method::POST, "/api/v1/campaigns/import/accounts/{id}:resync", false)]
    #[case(Method::PATCH, "/api/v1/campaigns/import/accounts/{id}", false)]
    #[case(Method::PATCH, "/api/v1/campaigns/import/objects/{id}", false)]
    fn idempotency_bypass(#[case] method: Method, #[case] operation: &str, #[case] bypass: bool) {
        assert_eq!(bypasses_idempotency(&method, operation), bypass);
    }
}
