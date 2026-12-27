-- recording_claim: a durable claim on a chunk row (plan db-external-calls-rest D3). A completion
-- ('publish') or the purge ('purge') commits a claim with a lease, runs its object-store calls with
-- no transaction open, and completes in a second short transaction. Expand only: the previous
-- binary ignores the columns. `purge_not_before` is a floor the purge never goes below: a retry that
-- takes over an expired publish claim raises it to the old lease + QUARANTINE (the first holder's
-- copy may still land); nothing lowers or clears it. No CHECK on claim_kind: the code writes only 'publish' and 'purge'.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE console.recording
    ADD COLUMN claim uuid NULL,
    ADD COLUMN claim_kind text NULL,
    ADD COLUMN claim_until timestamptz NULL,
    ADD COLUMN purge_not_before timestamptz NULL;
