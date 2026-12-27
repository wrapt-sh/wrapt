-- run_writes_in_flight: a sandbox run's dispatched writes that have not been recorded yet
-- (AG6d D13, PR review M4). The tool gate raises it with the charge of a dispatched write and
-- lowers it in the transaction that records the write's output, so a run that finishes while a
-- write is still running cannot end `succeeded` and then receive a pending proposal.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE loops.run ADD COLUMN writes_in_flight bigint NOT NULL DEFAULT 0 CHECK (writes_in_flight >= 0);
