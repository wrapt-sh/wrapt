-- invites_onboarding: admin invites with hashed single-use tokens, and the first-run gate's fact (ADR-0109).
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- An invite binds one email to a role. Only the SHA-256 of the 32-byte token is stored; the token
-- itself is shown once, in the create or resend response.
CREATE TABLE identity.invite (
    id uuid PRIMARY KEY,
    email text NOT NULL CHECK (email = lower(email) AND position('@' IN email) > 1),
    role text NOT NULL CHECK (role IN ('admin', 'member', 'guest')),
    token_hash bytea NOT NULL UNIQUE,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    redeemed_at timestamptz,
    redeemed_user_id uuid REFERENCES identity."user" (id),
    revoked_at timestamptz,
    revoked_by uuid REFERENCES identity."user" (id),
    revoke_reason text CHECK (revoke_reason IN ('revoked', 'resent', 'expired')),
    resent_from uuid REFERENCES identity.invite (id) ON DELETE SET NULL,
    delivery text NOT NULL CHECK (delivery IN ('link', 'email')),
    CHECK ((revoked_at IS NULL) = (revoke_reason IS NULL)),
    CHECK (redeemed_at IS NULL OR revoked_at IS NULL),
    CHECK ((redeemed_at IS NULL) = (redeemed_user_id IS NULL))
);

-- One open invite per email.
CREATE UNIQUE INDEX invite_open_email_idx ON identity.invite (email)
    WHERE redeemed_at IS NULL AND revoked_at IS NULL;

-- The admin list, newest first, and the sweeper's lookup of closed invites.
CREATE INDEX invite_created_idx ON identity.invite (created_at DESC, id DESC);
CREATE INDEX invite_created_by_idx ON identity.invite (created_by);

-- onboarded_at is null while the first-run gate applies; invited_by is the admin who invited.
ALTER TABLE identity."user" ADD COLUMN onboarded_at timestamptz;
ALTER TABLE identity."user" ADD COLUMN invited_by uuid;
ALTER TABLE identity."user" ADD CONSTRAINT user_invited_by_fkey
    FOREIGN KEY (invited_by) REFERENCES identity."user" (id) NOT VALID;

-- Nobody who is in today is gated.
UPDATE identity."user" SET onboarded_at = now() WHERE onboarded_at IS NULL;

-- The invite carried through the Google round trip (its hash, never the token), and whether the
-- authorization request asks for the account chooser.
ALTER TABLE identity.oidc_login ADD COLUMN invite_hash bytea;
ALTER TABLE identity.oidc_login ADD COLUMN prompt_select boolean NOT NULL DEFAULT false;
