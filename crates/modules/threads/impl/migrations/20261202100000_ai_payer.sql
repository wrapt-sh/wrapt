-- ai_payer: who pays for the agents' AI use on this instance (OV5d, ADR-0125 section 7).
-- Expand only (ADR-0003): one new singleton table; no existing table changes. It is a recorded
-- policy: it never decides which bucket a thread uses and never touches capacity_bucket.
-- chosen_by is staff attribution and is nulled when that person is erased (ADR-0019); the choice
-- stays with the instance. acceptance_id names the pooled-seat acceptance a `pooled_seats` choice
-- rests on.
--
-- Down path: the previous release ignores the table; to remove it after a rollback:
-- DROP TABLE threads.ai_payer.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE threads.ai_payer (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    choice text NOT NULL CHECK (choice IN ('company_account', 'pooled_seats', 'bring_your_own')),
    chosen_by uuid REFERENCES identity."user" (id) ON DELETE SET NULL,
    chosen_at timestamptz NOT NULL,
    acceptance_id uuid REFERENCES threads.pooled_acceptance (id)
);
