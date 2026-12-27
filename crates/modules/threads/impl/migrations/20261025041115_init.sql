-- init: the Threads schema (PRD-04 §7, ADR-0050, ADR-0052, ADR-0054; plan AG6a D2-D17).
-- Enumerations are text plus CHECK. Foreign keys go only to identity."user" (id) and graph.entity (id).
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- thread: one agentic session. Standard entity columns, the status machine of D2 and the computed
-- ACL of D9 (visibility, acl_principals, data_class). number comes from graph.key_seq_th (TH-n).
CREATE TABLE threads.thread (
    id uuid PRIMARY KEY,
    number bigint NOT NULL UNIQUE,
    version bigint NOT NULL DEFAULT 1,
    visibility text NOT NULL DEFAULT 'org' CHECK (visibility IN ('org', 'restricted')),
    acl_principals uuid[] NOT NULL DEFAULT '{}',
    data_class text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    created_via jsonb NOT NULL,
    updated_via jsonb NOT NULL,
    archived_at timestamptz,
    deleted_at timestamptz,
    kind text NOT NULL DEFAULT 'interactive' CHECK (kind IN ('interactive', 'loop_run')),
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 255),
    goal text NOT NULL DEFAULT '' CHECK (octet_length(goal) <= 102400),
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    status text NOT NULL DEFAULT 'queued' CHECK (status IN
        ('queued', 'provisioning', 'idle', 'running', 'suspended', 'resuming', 'done', 'failed')),
    waiting_reason text CHECK (waiting_reason IN ('reply', 'approval', 'capacity')),
    failure_class text CHECK (failure_class IN ('boot', 'repo_access', 'driver_failed', 'timeout', 'other')),
    failure_detail text CHECK (char_length(failure_detail) <= 2000),
    agent text NOT NULL CHECK (agent IN ('claude', 'codex')),
    model text NOT NULL CHECK (char_length(model) BETWEEN 1 AND 100),
    autonomy text NOT NULL DEFAULT 'autonomous' CHECK (autonomy IN ('autonomous', 'ask')),
    driver text NOT NULL DEFAULT 'none' CHECK (driver IN ('none', 'chat', 'console')),
    agent_session_id uuid,
    size text NOT NULL DEFAULT '4x16' CHECK (size IN ('2x8', '4x16', '8x32', '16x64')),
    image_channel text NOT NULL DEFAULT 'stable' CHECK (image_channel IN ('stable', 'canary')),
    keep_awake_until timestamptz,
    open_web boolean NOT NULL DEFAULT false,
    private boolean NOT NULL DEFAULT false,
    -- The one restricted data class the thread has ever been able to read; never cleared (D9).
    inherited_class text,
    -- Principals every context ref's ACL allowed, intersected over time; NULL = no source restriction (D9).
    source_principals uuid[],
    loop_run_ref text,
    result text CHECK (octet_length(result) <= 102400),
    context_text text NOT NULL DEFAULT '' CHECK (octet_length(context_text) <= 204800),
    queue_entered_at timestamptz,
    -- Highest threads.event.seq assigned; also the head of channel:thread:TH-n/output (D5).
    last_seq bigint NOT NULL DEFAULT 0,
    -- Highest threads.driver_command.seq assigned (D4).
    last_command_seq bigint NOT NULL DEFAULT 0,
    idle_since timestamptz,
    last_activity_at timestamptz,
    finished_at timestamptz,
    CONSTRAINT thread_failed_has_class CHECK (status <> 'failed' OR failure_class IS NOT NULL)
);
CREATE INDEX thread_owner_status ON threads.thread (owner_id, status) WHERE deleted_at IS NULL;
CREATE INDEX thread_status_updated ON threads.thread (status, updated_at) WHERE deleted_at IS NULL;
CREATE INDEX thread_queue ON threads.thread (kind, queue_entered_at, id) WHERE status = 'queued';
CREATE INDEX thread_acl ON threads.thread USING gin (acl_principals);
CREATE INDEX thread_title_trgm ON threads.thread USING gin (title public.gin_trgm_ops);
CREATE INDEX thread_deleted ON threads.thread (deleted_at) WHERE deleted_at IS NOT NULL;

-- thread_source: the company data sources of D8, one row per source the thread was started with
-- or has toggled. include_restricted records that the owner opted into the source's restricted class.
CREATE TABLE threads.thread_source (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    source text NOT NULL CHECK (source IN
        ('meetings', 'notes', 'tasks', 'crm', 'ab', 'web', 'product', 'revenue')),
    enabled boolean NOT NULL DEFAULT true,
    include_restricted boolean NOT NULL DEFAULT false,
    changed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (thread_id, source)
);

-- thread_repo: repositories of a thread. egress_entries come from the control plane's
-- repo-config acknowledgement (D4, D12).
CREATE TABLE threads.thread_repo (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    repo text NOT NULL CHECK (char_length(repo) BETWEEN 1 AND 200),
    branch text NOT NULL CHECK (char_length(branch) BETWEEN 1 AND 255),
    base_branch text NOT NULL CHECK (char_length(base_branch) BETWEEN 1 AND 255),
    created_branch boolean NOT NULL DEFAULT false,
    egress_entries text[] NOT NULL DEFAULT '{}',
    config_reported_at timestamptz,
    PRIMARY KEY (thread_id, repo)
);

CREATE TABLE threads.thread_member (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    role text NOT NULL CHECK (role IN ('owner', 'collaborator', 'viewer')),
    added_by uuid NOT NULL REFERENCES identity."user" (id),
    added_at timestamptz NOT NULL DEFAULT now(),
    last_input_at timestamptz,
    PRIMARY KEY (thread_id, user_id)
);
CREATE INDEX thread_member_user ON threads.thread_member (user_id);
CREATE UNIQUE INDEX thread_member_one_owner ON threads.thread_member (thread_id) WHERE role = 'owner';

-- context_ref: entities attached to a thread (mirrored as `attached` links).
CREATE TABLE threads.context_ref (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    ref text NOT NULL CHECK (char_length(ref) BETWEEN 1 AND 100),
    entity_id uuid NOT NULL REFERENCES graph.entity (id),
    note text NOT NULL DEFAULT '' CHECK (char_length(note) <= 1000),
    added_by uuid NOT NULL REFERENCES identity."user" (id),
    added_at timestamptz NOT NULL DEFAULT now(),
    removed_at timestamptz
);
CREATE UNIQUE INDEX context_ref_live ON threads.context_ref (thread_id, entity_id) WHERE removed_at IS NULL;
CREATE INDEX context_ref_entity ON threads.context_ref (entity_id);

-- event: the normalized chat stream (ADR-0052 §7). seq is dense per thread and is the offset of
-- channel:thread:TH-n/output. Monthly range partitions are created ahead by the job
-- threads.event_partitions (G9), copying events.outbox: the default partition means a write never
-- fails before it has run. The primary key contains the partition key.
CREATE TABLE threads.event (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    seq bigint NOT NULL,
    at timestamptz NOT NULL,
    generation bigint NOT NULL DEFAULT 0,
    turn text,
    origin text NOT NULL CHECK (origin IN ('chat', 'console', 'system')),
    kind text NOT NULL CHECK (char_length(kind) BETWEEN 1 AND 100),
    actor jsonb,
    payload jsonb NOT NULL,
    event_id uuid NOT NULL,
    PRIMARY KEY (thread_id, seq, at)
) PARTITION BY RANGE (at);
CREATE TABLE threads.event_default PARTITION OF threads.event DEFAULT;
CREATE INDEX event_event_id ON threads.event (event_id);

-- event_receipt: at-least-once ingest dedupe; a retried batch is answered with the same seqs.
CREATE TABLE threads.event_receipt (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    event_id uuid NOT NULL,
    seq bigint NOT NULL,
    received_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (thread_id, event_id)
);
CREATE INDEX event_receipt_seq ON threads.event_receipt (thread_id, seq);

-- event_blob: payload fields over 64 KB (D5), referenced as "blob:<id>".
CREATE TABLE threads.event_blob (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    seq bigint NOT NULL,
    field text NOT NULL CHECK (char_length(field) BETWEEN 1 AND 50),
    content bytea NOT NULL,
    bytes bigint NOT NULL CHECK (bytes >= 0),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX event_blob_thread ON threads.event_blob (thread_id, seq);

-- sandbox: the desired-state record of one thread's VM (D2). The core never calls a provider; the
-- control plane long-polls desired_state, acts, and reports state with the generation it saw.
CREATE TABLE threads.sandbox (
    id text PRIMARY KEY CHECK (id ~ '^th-[0-9]{1,18}$'),
    thread_id uuid NOT NULL UNIQUE REFERENCES threads.thread (id),
    desired_state text NOT NULL CHECK (desired_state IN ('running', 'suspended', 'cold', 'finished', 'purged')),
    -- ADR-0050 states plus 'pending' (no report yet) and 'failed'.
    state text NOT NULL DEFAULT 'pending' CHECK (state IN
        ('pending', 'claiming', 'attaching', 'booting', 'ready', 'suspending', 'suspended_hot',
         'suspended_cold', 'resuming', 'terminated', 'failed')),
    generation bigint NOT NULL DEFAULT 1,
    attempt bigint NOT NULL DEFAULT 0,
    last_transition text,
    machine jsonb,
    address inet,
    workspace_ref text,
    snapshot_ref text,
    running_seconds bigint NOT NULL DEFAULT 0,
    dirty boolean NOT NULL DEFAULT false,
    grant_state text NOT NULL DEFAULT 'none' CHECK (grant_state IN ('none', 'issuing', 'live', 'revoking')),
    grant_intent_at timestamptz,
    grant_id uuid,
    desired_changed_at timestamptz NOT NULL DEFAULT now(),
    last_report_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX sandbox_pending ON threads.sandbox (desired_changed_at) WHERE state <> 'terminated';
CREATE INDEX sandbox_address ON threads.sandbox (address) WHERE address IS NOT NULL;

-- provision_step: the start-up steps of THR-FR-10 per generation.
CREATE TABLE threads.provision_step (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    generation bigint NOT NULL,
    key text NOT NULL CHECK (char_length(key) BETWEEN 1 AND 50),
    state text NOT NULL CHECK (state IN ('pending', 'running', 'done', 'failed', 'skipped')),
    started_at timestamptz,
    finished_at timestamptz,
    detail text CHECK (char_length(detail) <= 1000),
    PRIMARY KEY (thread_id, generation, key)
);

-- driver_command: commands for the in-VM driver (send, interrupt, approve, ...), acknowledged by seq.
CREATE TABLE threads.driver_command (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    seq bigint NOT NULL,
    generation bigint NOT NULL,
    kind text NOT NULL CHECK (kind IN
        ('send', 'interrupt', 'approve', 'switch_driver', 'set_permission_mode', 'restart_driver',
         'scrub_credentials', 'stop')),
    payload jsonb NOT NULL,
    created_by uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    acked_at timestamptz,
    outcome text CHECK (outcome IN ('ok', 'failed', 'skipped')),
    PRIMARY KEY (thread_id, seq)
);
CREATE INDEX driver_command_open ON threads.driver_command (thread_id, seq) WHERE acked_at IS NULL;

CREATE TABLE threads.approval (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    generation bigint NOT NULL,
    kind text NOT NULL CHECK (kind IN ('tool', 'question')),
    call_id text,
    tool text,
    request jsonb NOT NULL,
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'resolved', 'expired')),
    decision text CHECK (decision IN ('allow_once', 'allow_thread', 'deny')),
    decided_by uuid REFERENCES identity."user" (id),
    decided_at timestamptz,
    message text CHECK (char_length(message) <= 2000),
    requested_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX approval_thread ON threads.approval (thread_id, status);
CREATE INDEX approval_pending ON threads.approval (requested_at) WHERE status = 'pending';

CREATE TABLE threads.pr_link (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    repo text NOT NULL,
    number bigint NOT NULL,
    url text NOT NULL CHECK (char_length(url) <= 2000),
    head_branch text,
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'merged', 'closed')),
    linked_by uuid REFERENCES identity."user" (id),
    linked_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (thread_id, repo, number)
);

CREATE TABLE threads.thread_usage (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    model text NOT NULL,
    input bigint NOT NULL DEFAULT 0,
    cache_read bigint NOT NULL DEFAULT 0,
    cache_write bigint NOT NULL DEFAULT 0,
    output bigint NOT NULL DEFAULT 0,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (thread_id, model)
);

-- thread_handover: the recoverable sequence of D16; phase is its state.
CREATE TABLE threads.thread_handover (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    from_user uuid NOT NULL REFERENCES identity."user" (id),
    to_user uuid NOT NULL REFERENCES identity."user" (id),
    requested_by uuid NOT NULL REFERENCES identity."user" (id),
    phase text NOT NULL DEFAULT 'requested' CHECK (phase IN
        ('requested', 'scrubbing', 'completed', 'declined', 'cancelled')),
    requested_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    completed_at timestamptz
);
CREATE UNIQUE INDEX thread_handover_open ON threads.thread_handover (thread_id)
    WHERE phase IN ('requested', 'scrubbing');

-- user_freeze: the per-user kill switch (D13); unfreezing deletes the row (audited).
CREATE TABLE threads.user_freeze (
    user_id uuid PRIMARY KEY REFERENCES identity."user" (id),
    frozen_by uuid NOT NULL REFERENCES identity."user" (id),
    frozen_at timestamptz NOT NULL DEFAULT now(),
    reason text CHECK (char_length(reason) <= 1000)
);

-- The seat pool (ADR-0054 as decided 2026-10-25, D6, D7).
CREATE TABLE threads.capacity_bucket (
    id uuid PRIMARY KEY,
    label text NOT NULL UNIQUE CHECK (char_length(label) BETWEEN 1 AND 100),
    provider text NOT NULL CHECK (provider IN ('anthropic', 'openai')),
    plan text NOT NULL DEFAULT '' CHECK (char_length(plan) <= 100),
    sharing text NOT NULL CHECK (sharing IN ('personal', 'org_seat', 'pooled')),
    holder_id uuid REFERENCES identity."user" (id),
    slots bigint NOT NULL DEFAULT 1 CHECK (slots BETWEEN 1 AND 20),
    status text NOT NULL DEFAULT 'ok' CHECK (status IN ('ok', 'cooling', 'unhealthy', 'disabled', 'draining')),
    cooling_until timestamptz,
    last_error text CHECK (char_length(last_error) <= 1000),
    last_checked_at timestamptz,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    CONSTRAINT capacity_bucket_holder_check CHECK (sharing = 'pooled' OR holder_id IS NOT NULL)
);
CREATE INDEX capacity_bucket_status ON threads.capacity_bucket (provider, status);

-- pool_credential: sealed with AES-256-GCM under [threads] seat_key (D7); never plaintext, never read back.
CREATE TABLE threads.pool_credential (
    id uuid PRIMARY KEY,
    bucket_id uuid NOT NULL REFERENCES threads.capacity_bucket (id),
    credential_type text NOT NULL CHECK (credential_type IN ('claude_oauth_token', 'codex_auth_json')),
    ciphertext bytea NOT NULL,
    nonce bytea NOT NULL,
    key_id text NOT NULL,
    fingerprint text NOT NULL CHECK (char_length(fingerprint) <= 8),
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    rotated_at timestamptz,
    revoked_at timestamptz
);
CREATE UNIQUE INDEX pool_credential_live ON threads.pool_credential (bucket_id) WHERE revoked_at IS NULL;

-- pool_lease: a seat slot held by a thread or loop run. active -> releasing -> released; a releasing
-- lease still occupies its slot until the holder's sandbox confirms the credential is gone (D6).
CREATE TABLE threads.pool_lease (
    id uuid PRIMARY KEY,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'releasing', 'released')),
    fence bigint NOT NULL UNIQUE,
    holder_kind text NOT NULL CHECK (holder_kind IN ('thread', 'loop_run')),
    holder_ref text NOT NULL,
    thread_id uuid REFERENCES threads.thread (id),
    bucket_id uuid NOT NULL REFERENCES threads.capacity_bucket (id),
    credential_id uuid NOT NULL REFERENCES threads.pool_credential (id),
    acquired_at timestamptz NOT NULL DEFAULT now(),
    release_requested_at timestamptz,
    released_at timestamptz,
    release_reason text CHECK (char_length(release_reason) <= 200)
);
CREATE INDEX pool_lease_bucket_state ON threads.pool_lease (bucket_id, state) WHERE state <> 'released';
CREATE UNIQUE INDEX pool_lease_active_thread ON threads.pool_lease (thread_id) WHERE state = 'active' AND thread_id IS NOT NULL;
CREATE UNIQUE INDEX pool_lease_active_holder ON threads.pool_lease (holder_kind, holder_ref) WHERE state = 'active';
CREATE INDEX pool_lease_releasing ON threads.pool_lease (release_requested_at) WHERE state = 'releasing';

-- pool_usage: the latest window meter per bucket. window_kind avoids the reserved word WINDOW.
CREATE TABLE threads.pool_usage (
    bucket_id uuid NOT NULL REFERENCES threads.capacity_bucket (id),
    window_kind text NOT NULL CHECK (window_kind IN ('five_hour', 'weekly')),
    used_pct double precision NOT NULL CHECK (used_pct BETWEEN 0 AND 100),
    resets_at timestamptz,
    reported_at timestamptz NOT NULL DEFAULT now(),
    source text NOT NULL CHECK (source IN ('driver', 'probe')),
    PRIMARY KEY (bucket_id, window_kind)
);

-- pooled_acceptance: the owner's recorded acceptance of option (d); without a row no pooled bucket is eligible.
CREATE TABLE threads.pooled_acceptance (
    id uuid PRIMARY KEY,
    accepted_by uuid NOT NULL REFERENCES identity."user" (id),
    accepted_at timestamptz NOT NULL DEFAULT now(),
    note text NOT NULL DEFAULT '' CHECK (char_length(note) <= 2000),
    reference text NOT NULL DEFAULT '' CHECK (char_length(reference) <= 500)
);

-- capacity_quota: the single row admissions lock FOR UPDATE (D3), so concurrent admissions cannot
-- both pass the cap check. next_fence is the counter of pool_lease.fence (monotonic, never reused).
CREATE TABLE threads.capacity_quota (
    id bigint PRIMARY KEY CHECK (id = 1),
    next_fence bigint NOT NULL DEFAULT 1,
    updated_at timestamptz NOT NULL DEFAULT now()
);
INSERT INTO threads.capacity_quota (id) VALUES (1);

CREATE TABLE threads.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);
