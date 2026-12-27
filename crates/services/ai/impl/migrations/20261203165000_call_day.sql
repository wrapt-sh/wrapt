SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The daily summary of `ai.call` (retention plan D4): one row per UTC day, route, model and actor
-- type. It holds totals only, no person ids, so it is an aggregate without identifiers and is
-- kept while the call rows expire after their horizon.
CREATE TABLE ai.call_day (
    day date NOT NULL,
    route text NOT NULL,
    model text NOT NULL,
    actor_type text NOT NULL,
    calls bigint NOT NULL,
    failed bigint NOT NULL,
    input_tokens bigint NOT NULL,
    output_tokens bigint NOT NULL,
    cache_read_tokens bigint NOT NULL,
    cache_creation_tokens bigint NOT NULL,
    web_search_requests bigint NOT NULL,
    latency_ms_sum bigint NOT NULL,
    summarised_at timestamptz NOT NULL,
    PRIMARY KEY (day, route, model, actor_type)
);

-- One row per summarised UTC day: the call delete requires it, and a day is counted once.
CREATE TABLE ai.call_day_done (
    day date PRIMARY KEY,
    summarised_at timestamptz NOT NULL
);
