-- agent_request: durable idempotency of the agent write tools (CM5, plan amendment A7). A direct
-- write inserts its row in the transaction of its effect where that is one Campaigns transaction;
-- a proposal or a write through another module records it right after. The same key with the same
-- request hash replays the stored result; another hash is an idempotency conflict. `actor_key` is
-- `<agent reference>:<user id>` (or `pat:<user id>`), so the per-source rate limit counts rows by
-- its prefix. Rows expire with the privacy sweep after 90 days, like `agent_action`.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE campaigns.agent_request (
    actor_key text NOT NULL,
    idempotency_key text NOT NULL,
    request_hash text NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (actor_key, idempotency_key)
);

CREATE INDEX agent_request_created ON campaigns.agent_request (created_at);

-- agent_first_write: the first write of an agent to a campaign records one activity entry
-- (`campaigns.agent.engaged`); this row makes that happen once, in the writing transaction.
CREATE TABLE campaigns.agent_first_write (
    campaign_id uuid PRIMARY KEY REFERENCES campaigns.campaign (id) ON DELETE CASCADE,
    source text NOT NULL,
    created_at timestamptz NOT NULL
);
