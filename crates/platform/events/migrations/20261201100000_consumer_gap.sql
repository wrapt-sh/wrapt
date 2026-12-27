-- consumer_gap: events a consumer lost because retention trimmed them while its plugin was off (ADR-0006
-- "Retention", D8). One row per consumer: the range of feed_seq numbers (not a count; the sequence is not
-- dense) that were deleted past its cursor, written by the events.partitions job in the transaction that
-- deletes them, and reported once through an audit entry by the consumer's next step (reported_at).
-- No personal data. Additive; the previous binary (N-1) never reads it (ADR-0003).
-- Qualify every object with the crate's schema (events.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE events.consumer_gap (
    consumer text PRIMARY KEY,
    from_feed_seq bigint NOT NULL,
    through_feed_seq bigint NOT NULL CHECK (through_feed_seq >= from_feed_seq),
    recorded_at timestamptz NOT NULL DEFAULT now(),
    reported_at timestamptz
);
