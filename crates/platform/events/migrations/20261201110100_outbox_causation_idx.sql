-- Database audit P18, step 2: the parent index ONLY (invalid until every partition has a matching
-- attached index) and the attach of the default partition's index, in one transaction. On a fresh database
-- only the default partition exists, so the parent is valid at once. Partitions created from now on by
-- CREATE TABLE ... PARTITION OF get a matching index automatically; older weekly partitions are indexed by
-- the events.partitions job. Additive; the previous binary never reads it (ADR-0003).
-- Qualify every object with the crate's schema (events.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- ON ONLY creates an invalid parent index and scans no rows, so there is nothing to build concurrently.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX outbox_causation_id_idx ON ONLY events.outbox (causation_id) WHERE causation_id IS NOT NULL;
ALTER INDEX events.outbox_causation_id_idx ATTACH PARTITION events.outbox_default_causation_id_idx;
