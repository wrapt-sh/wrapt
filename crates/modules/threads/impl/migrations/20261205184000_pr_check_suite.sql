-- pr_check_suite: TC9b. Expand only. The check suites of a linked pull request's head commit, one
-- row per suite, versioned by GitHub's `updated_at` (an older event changes nothing, a rerun on
-- the same commit replaces the row). `pr_link.checks_hydrated_sha` is the head commit whose suites
-- were all read from GitHub; until it equals `head_sha` the pull request is never "Ready to
-- merge". `pr_link.base_ref` is the branch the pull request merges into, as GitHub last reported
-- it (TC9a's follow-up for the popover). The previous release (N-1) reads and writes none of
-- them; their defaults keep its inserts valid. The statements are idempotent, so the file can be
-- run again.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.pr_link
    ADD COLUMN IF NOT EXISTS checks_hydrated_sha text,
    ADD COLUMN IF NOT EXISTS base_ref text;

CREATE TABLE IF NOT EXISTS threads.pr_check_suite (
    pr_link_id uuid NOT NULL REFERENCES threads.pr_link (id) ON DELETE CASCADE,
    suite_id bigint NOT NULL,
    head_sha text NOT NULL CHECK (char_length(head_sha) BETWEEN 1 AND 64),
    status text NOT NULL CHECK (char_length(status) BETWEEN 1 AND 64),
    conclusion text CHECK (char_length(conclusion) BETWEEN 1 AND 64),
    runs bigint NOT NULL CHECK (runs >= 0),
    provider_updated_at timestamptz NOT NULL,
    PRIMARY KEY (pr_link_id, suite_id)
);
