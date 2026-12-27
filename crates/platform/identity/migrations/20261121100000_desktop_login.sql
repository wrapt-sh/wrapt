-- desktop_login: the one-time codes and login tickets of the desktop sign-in through the system
-- browser (OS3g, ADR-0116 section 2, ADR-0009). Qualify every object with the crate's schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Only SHA-256 values are stored: of the code, of the ticket, of the shell's binding and of the PKCE
-- verifier (as the challenge). A code works once for 60 seconds while the session that approved it is
-- live; the token call marks it used first and issues a ticket on the same row; the session call marks
-- the ticket used first and starts a session that takes `sign_in_method` and `auth_time` from the
-- approving session, so a desktop sign-in is never fresher than the browser sign-in behind it.
CREATE TABLE identity.desktop_login (
    code_hash bytea PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    session_id uuid NOT NULL REFERENCES identity.session (id),
    code_challenge text NOT NULL,
    binding_hash text NOT NULL,
    redirect_uri text NOT NULL,
    purpose text NOT NULL CHECK (purpose IN ('sign_in', 'step_up')),
    return_path text NOT NULL,
    sign_in_method text NOT NULL CHECK (sign_in_method IN ('google', 'dev')),
    auth_time timestamptz,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    ticket_hash bytea,
    ticket_expires_at timestamptz,
    ticket_used_at timestamptz
);

CREATE INDEX desktop_login_user_idx ON identity.desktop_login (user_id);
CREATE INDEX desktop_login_session_idx ON identity.desktop_login (session_id);
CREATE UNIQUE INDEX desktop_login_ticket_idx ON identity.desktop_login (ticket_hash);
CREATE INDEX desktop_login_created_idx ON identity.desktop_login (created_at);
