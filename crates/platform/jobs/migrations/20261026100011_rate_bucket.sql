-- rate_bucket: token buckets behind `Jobs::rate_limit`, so every process shares one provider
-- rate (ADR-0007, SV3 D9). One row per key; the refill is computed from `updated_at` with the
-- caller's injected clock, so there is no clock default.
-- Qualify every object with the crate's schema (jobs.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE jobs.rate_bucket (
    key text PRIMARY KEY,
    tokens double precision NOT NULL CHECK (tokens >= 0),
    per_minute bigint NOT NULL CHECK (per_minute > 0),
    updated_at timestamptz NOT NULL
);

-- The purge deletes buckets that have been idle for a day.
CREATE INDEX rate_bucket_updated_idx ON jobs.rate_bucket (updated_at);
