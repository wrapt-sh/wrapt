-- Audit viewer indexes (PH1 D3). Partitioned parents cannot use CONCURRENTLY.
-- Development only (ADR-0092): there is no production data and the dev tables are small.
-- New partitions inherit these indexes; the ordinary migration transaction is intentional.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX entry_occurred_at_id_idx ON audit.entry (occurred_at, id);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX entry_actor_user_id_occurred_at_idx ON audit.entry (actor_user_id, occurred_at);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX entry_subject_ref_occurred_at_idx ON audit.entry (subject_ref, occurred_at);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX entry_correlation_id_idx ON audit.entry (correlation_id);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX entry_event_id_idx ON audit.entry (event_id);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX agent_call_occurred_at_id_idx ON audit.agent_call (occurred_at, id);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX agent_call_actor_user_id_occurred_at_idx ON audit.agent_call (actor_user_id, occurred_at);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX agent_call_subject_ref_occurred_at_idx ON audit.agent_call (subject_ref, occurred_at);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX agent_call_correlation_id_idx ON audit.agent_call (correlation_id);

