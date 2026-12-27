-- directory_rules_copy: when the CRM's domain rules and match overrides were copied into the
-- Directory (ADR-0126 "As built: DR4", plan DR4 task 7). Expand only: a nullable column nothing
-- older reads or writes (ADR-0003, N-1); the previous binary's statements on this one-row table
-- run unchanged.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE directory.sync_state ADD COLUMN rules_copied_at timestamptz;
