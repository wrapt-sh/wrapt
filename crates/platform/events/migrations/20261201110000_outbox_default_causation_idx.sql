-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Database audit P18: `causation::chain` reads the outbox by causation_id and nothing indexes it. The default
-- partition's index comes first and alone; the parent index and the attach follow in the next migration, so
-- an interrupted run never leaves a committed invalid parent index. Weekly partitions that already exist get
-- theirs from the events.partitions job (their names are run-time names).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY outbox_default_causation_id_idx ON events.outbox_default (causation_id) WHERE causation_id IS NOT NULL;
