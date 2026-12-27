-- opencode_agent: OpenCode as a third thread agent with API-key AI accounts (ADR-0118).
-- * `thread.agent` gains `opencode`.
-- * `capacity_bucket.provider` gains `anthropic_api` and `openai_api` (an API key, billed per use),
--   and `pool_credential.credential_type` gains `anthropic_api_key` and `openai_api_key`.
-- * `thread.agent_session_key` keeps an agent session id that is not a UUID (OpenCode's `ses_…`);
--   `agent_session_id` stays the UUID of Claude and Codex. Nullable, so adding it is cheap.
-- The three CHECKs that grow are re-added NOT VALID, then validated (every existing row satisfies
-- the wider set). `session_archive` and Loops are unchanged: OpenCode has no archives and no loops.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE threads.thread DROP CONSTRAINT thread_agent_check;
ALTER TABLE threads.thread
    ADD CONSTRAINT thread_agent_check CHECK (agent IN ('claude', 'codex', 'opencode')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE threads.thread VALIDATE CONSTRAINT thread_agent_check;

ALTER TABLE threads.thread ADD COLUMN agent_session_key text NULL;
ALTER TABLE threads.thread
    ADD CONSTRAINT thread_agent_session_key_check
    CHECK (char_length(agent_session_key) BETWEEN 1 AND 256) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE threads.thread VALIDATE CONSTRAINT thread_agent_session_key_check;

-- squawk-ignore ban-drop-constraint
ALTER TABLE threads.capacity_bucket DROP CONSTRAINT capacity_bucket_provider_check;
ALTER TABLE threads.capacity_bucket
    ADD CONSTRAINT capacity_bucket_provider_check
    CHECK (provider IN ('anthropic', 'openai', 'anthropic_api', 'openai_api')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE threads.capacity_bucket VALIDATE CONSTRAINT capacity_bucket_provider_check;

-- squawk-ignore ban-drop-constraint
ALTER TABLE threads.pool_credential DROP CONSTRAINT pool_credential_credential_type_check;
ALTER TABLE threads.pool_credential
    ADD CONSTRAINT pool_credential_credential_type_check
    CHECK (credential_type IN
        ('claude_oauth_token', 'codex_auth_json', 'anthropic_api_key', 'openai_api_key')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE threads.pool_credential VALIDATE CONSTRAINT pool_credential_credential_type_check;
