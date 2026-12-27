-- cli_login: the one-time authorization codes of the CLI loopback login (ADR-0012 plan D7, ADR-0009).
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Only the SHA-256 of a code is stored. A code works once, for 120 seconds, while the session that
-- approved it is live; the exchange locks the row, marks it used and creates the token in one transaction.
CREATE TABLE identity.cli_login (
    code_hash bytea PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    session_id uuid NOT NULL REFERENCES identity.session (id),
    code_challenge text NOT NULL,
    redirect_uri text NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz
);

CREATE INDEX cli_login_user_idx ON identity.cli_login (user_id);
CREATE INDEX cli_login_session_idx ON identity.cli_login (session_id);
