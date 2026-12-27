-- no-transaction
-- resource_binding_exclusive: one project per exclusive resource (ADR-0112 "Repos are bindings").
-- Expand only: a partial unique index; no column or write path the previous release uses changes.
-- It enforces in the database what the service checked in a read, so two simultaneous bindings of
-- one Stripe account to different projects cannot both commit. The kinds named here are the
-- registry's `EXCLUSIVE_RESOURCE_KINDS`; add a kind in both places. Data safety: the registry
-- tables are new in this release, so no existing row can hold a duplicate; if one did, the index
-- build fails loudly and nothing is relabelled.
-- Qualify every object with the crate's schema (projects.<name>); see ADR-0003.
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY resource_binding_exclusive_key
    ON projects.resource_binding (kind, external_id)
    WHERE kind IN ('stripe_account');
