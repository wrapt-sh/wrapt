-- BD7c1 (PRD-11 section 4, plan 2026-11-01-boards-v1-polish-ui): two small tables.
--
-- user_shortcut: one row per person with their keyboard shortcut overrides (binding id to chord).
-- It is person-linked, so the privacy handler exports and erases it. There is no foreign key to
-- identity: a module never reaches another module's tables.
--
-- viewer_sample: five-minute buckets of the most people and editors a board had open (viewer
-- count history). Aggregate counts only: no user ids, names or per-person times, so it is not
-- personal data (ADR-0019, "aggregates without identifiers"); rows older than 90 days are pruned
-- when a sample is written, and a board's samples go with the board.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE boards.user_shortcut (
    user_id uuid PRIMARY KEY,
    bindings jsonb NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE TABLE boards.viewer_sample (
    board_id uuid NOT NULL REFERENCES boards.board (id) ON DELETE CASCADE,
    bucket_start timestamptz NOT NULL,
    -- Peak counts of people on one board in five minutes stay small, so integer is enough.
    -- squawk-ignore prefer-bigint-over-int
    peak_viewers integer NOT NULL CHECK (peak_viewers >= 0),
    -- squawk-ignore prefer-bigint-over-int
    peak_editors integer NOT NULL CHECK (peak_editors >= 0),
    PRIMARY KEY (board_id, bucket_start)
);
