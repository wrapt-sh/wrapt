-- publish_claim: the claim of a flag payload publication (plan D5). The publish job commits a
-- claim with a lease, uploads the payload objects with no transaction open, and completes in a
-- second short transaction. An expired claim is taken over by the next job. Expand only: an
-- older release neither reads nor writes the table (ADR-0003, N-1). No foreign key (the plugin
-- purge deletes tables in any order; the key is the client's public key).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE experiments.publish_claim (
    client_key text PRIMARY KEY,
    holder uuid NOT NULL,
    version bigint NOT NULL,
    claimed_at timestamptz NOT NULL,
    lease_until timestamptz NOT NULL
);
