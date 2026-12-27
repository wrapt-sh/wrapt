SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Content-free request attribution and provider token counts (SV5 D10).
CREATE TABLE ai.call (
    id uuid PRIMARY KEY,
    created_at timestamptz NOT NULL,
    finished_at timestamptz,
    route text NOT NULL,
    prompt_id text NOT NULL,
    prompt_version bigint NOT NULL,
    model text NOT NULL,
    served_model text,
    provider text NOT NULL,
    geo text,
    lane text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('call', 'schema_retry', 'truncation_retry', 'continuation', 'agent_turn', 'batch_item', 'rerun')),
    actor jsonb NOT NULL,
    on_behalf_of uuid NOT NULL,
    subject_ref text,
    run_ref text,
    thread_ref text,
    input_refs text[] NOT NULL,
    data_classes text[] NOT NULL,
    input_tokens bigint NOT NULL DEFAULT 0,
    output_tokens bigint NOT NULL DEFAULT 0,
    cache_read_tokens bigint NOT NULL DEFAULT 0,
    cache_creation_tokens bigint NOT NULL DEFAULT 0,
    web_search_requests bigint NOT NULL DEFAULT 0,
    iterations bigint NOT NULL DEFAULT 0,
    fallback_used boolean NOT NULL DEFAULT false,
    stop_reason text,
    refusal_category text,
    outcome text NOT NULL CHECK (outcome IN ('pending', 'succeeded', 'refused', 'truncated', 'schema_invalid', 'rate_limited', 'overloaded', 'spend_limit', 'unavailable', 'timeout', 'invalid_request', 'auth', 'route_disabled', 'not_configured', 'unknown_route', 'class_not_allowed', 'residency', 'already_collected', 'missing_original', 'cancelled', 'internal')),
    error_code text,
    latency_ms bigint,
    attempts bigint NOT NULL DEFAULT 0,
    request_id text,
    batch_id text,
    custom_id text
);
CREATE INDEX call_route_created_at_idx ON ai.call (route, created_at);
CREATE INDEX call_run_ref_idx ON ai.call (run_ref);
CREATE INDEX call_subject_ref_idx ON ai.call (subject_ref);

CREATE TABLE ai.rate_gate (
    provider text NOT NULL,
    model text NOT NULL,
    blocked_until timestamptz NOT NULL,
    requests_limit bigint,
    requests_remaining bigint,
    requests_reset timestamptz,
    input_tokens_limit bigint,
    input_tokens_remaining bigint,
    input_tokens_reset timestamptz,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (provider, model)
);

-- Durable, content-free submission manifest for G5 (SV5 D14).
CREATE TABLE ai.batch (
    id text PRIMARY KEY,
    route text NOT NULL,
    prompt_version bigint NOT NULL,
    model text NOT NULL,
    actor jsonb NOT NULL,
    on_behalf_of uuid NOT NULL,
    item_count bigint NOT NULL,
    created_at timestamptz NOT NULL,
    collected_at timestamptz
);
CREATE TABLE ai.batch_item (
    batch_id text NOT NULL REFERENCES ai.batch (id),
    custom_id text NOT NULL,
    input_refs text[] NOT NULL,
    data_classes text[] NOT NULL,
    subject_ref text,
    run_ref text,
    thread_ref text,
    state text NOT NULL CHECK (state IN ('pending', 'collected', 'rerun', 'failed')),
    ai_call_id uuid REFERENCES ai.call (id),
    PRIMARY KEY (batch_id, custom_id)
);
