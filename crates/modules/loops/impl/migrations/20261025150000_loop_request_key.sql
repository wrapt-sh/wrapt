-- loop_request_key: idempotent creates through the agent tool `loops.create` (AG7 D9, PRD-05 §9).
-- A request key is the caller-chosen `idempotency_key` of one create; a replay by the same user
-- returns the loop the first request made, a different request under the same key is refused.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE loops.loop ADD COLUMN request_key text CHECK (char_length(request_key) BETWEEN 1 AND 200);
ALTER TABLE loops.loop ADD COLUMN request_hash bytea;

-- loops.loop is created by 20261025093955_create_loops in the same release, so it is empty when
-- this runs and a plain (transactional) index build blocks nothing.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX loop_request_key_idx ON loops.loop (created_by, request_key) WHERE request_key IS NOT NULL;
