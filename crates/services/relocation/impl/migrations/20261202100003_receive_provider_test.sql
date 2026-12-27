-- receive_provider_test: a sign-in provider test the target finishes (OV4f Group D, plan D7).
-- The source registers the test's OIDC state and PKCE verifier over the authenticated channel
-- (`POST receives/{id}/provider-tests`); the fenced target's relay route exchanges the code with
-- the target's own credentials and records the result here, which the source reads (MAC'd). The
-- verifier is sealed (D9); the state is kept only as its hash. Nothing in it is clear.
-- Qualify every object with the crate's schema (relocation.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE relocation.receive_provider_test (
    receive_id uuid NOT NULL REFERENCES relocation.receive (id) ON DELETE CASCADE,
    state_hash bytea NOT NULL,                            -- SHA-256 of the OIDC state
    provider_slug text NOT NULL,                          -- the target's file-configured provider
    verifier_sealed bytea NOT NULL,                       -- the PKCE verifier, sealed (D9)
    verifier_nonce bytea NOT NULL,
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'passed', 'failed')),
    detail text,                                          -- a closed sentence, never issuer text
    created_at timestamptz NOT NULL,
    tested_at timestamptz,
    PRIMARY KEY (receive_id, state_hash)
);
