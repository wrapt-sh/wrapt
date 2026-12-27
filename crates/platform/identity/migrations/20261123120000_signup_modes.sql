-- signup_modes: who may create an account (OS6d, ADR-0120 sections 4 and 5).
-- Expand only (ADR-0003): two new tables and nothing else. A missing `signup_policy` row means
-- mode `invite` (today's behaviour), so the migration inserts nothing and the previous binary,
-- which does not know the tables, sees no change. The cross-column shape check of
-- `signup_request` is added NOT VALID and validated by the next migration. Qualify every object
-- with the crate's schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The instance's sign-up policy: one row at most. `revision` is bumped by every change (If-Match).
-- Holds no personal data (ADR-0019): `domains` are company domains, not people.
CREATE TABLE identity.signup_policy (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    mode text NOT NULL DEFAULT 'invite' CHECK (mode IN ('invite', 'domain', 'approval', 'closed')),
    domains text[] NOT NULL DEFAULT ARRAY[]::text[] CHECK (cardinality(domains) <= 50),
    domain_role text NOT NULL DEFAULT 'member' CHECK (domain_role IN ('member', 'guest')),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision >= 1),
    updated_by uuid REFERENCES identity."user" (id) ON DELETE SET NULL,
    updated_at timestamptz NOT NULL
);

-- A person's request to join: the emailed confirmation (`unconfirmed`, mail source) and the
-- admin's queue (`pending`). No user row exists until approval. Approval clears `email`,
-- `email_hash` and `token_hash`, so an approved row keeps only the user, the role and the
-- decision; the user's privacy handler deletes it explicitly (erasure pseudonymizes the user, no
-- cascade fires). Personal data class: staff, purpose a request to join (ADR-0019).
-- `expires_at` is the confirmation lifetime of an unconfirmed row and the retention of the rest.
CREATE TABLE identity.signup_request (
    id uuid PRIMARY KEY,
    email_hash bytea CHECK (email_hash IS NULL OR octet_length(email_hash) = 32),
    email text CHECK (email IS NULL OR char_length(email) BETWEEN 3 AND 320),
    source text NOT NULL CHECK (source IN ('mail', 'oidc')),
    token_hash bytea CHECK (token_hash IS NULL OR octet_length(token_hash) = 32),
    status text NOT NULL CHECK (status IN ('unconfirmed', 'pending', 'approved', 'denied')),
    role text CHECK (role IN ('member', 'guest', 'admin')),
    requested_at timestamptz NOT NULL,
    confirmed_at timestamptz,
    expires_at timestamptz NOT NULL,
    decided_by uuid REFERENCES identity."user" (id) ON DELETE SET NULL,
    decided_at timestamptz,
    user_id uuid REFERENCES identity."user" (id) ON DELETE CASCADE
);

-- At most one live request per address.
CREATE UNIQUE INDEX signup_request_live_idx ON identity.signup_request (email_hash)
    WHERE status IN ('unconfirmed', 'pending');
CREATE UNIQUE INDEX signup_request_token_idx ON identity.signup_request (token_hash)
    WHERE token_hash IS NOT NULL;
CREATE INDEX signup_request_status_idx ON identity.signup_request (status, expires_at);
CREATE INDEX signup_request_user_idx ON identity.signup_request (user_id) WHERE user_id IS NOT NULL;

ALTER TABLE identity.signup_request
    ADD CONSTRAINT signup_request_shape CHECK (
        CASE status
            WHEN 'unconfirmed' THEN source = 'mail' AND token_hash IS NOT NULL
                AND email IS NOT NULL AND email_hash IS NOT NULL AND user_id IS NULL
            WHEN 'pending' THEN token_hash IS NULL
                AND email IS NOT NULL AND email_hash IS NOT NULL AND user_id IS NULL
            WHEN 'denied' THEN token_hash IS NULL AND email_hash IS NOT NULL AND user_id IS NULL
            WHEN 'approved' THEN email IS NULL AND email_hash IS NULL AND token_hash IS NULL
                AND user_id IS NOT NULL AND role IS NOT NULL
        END
    ) NOT VALID;
