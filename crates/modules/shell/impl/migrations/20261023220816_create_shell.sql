-- create_shell: the shell's tables (ADR-0090, plan SV8a D2): the Inbox (items and their processed
-- occurrences), comments, saved views, user and notification preferences, and the consumers'
-- dedupe table. Enums are text with CHECKs that use ADR-0090's exact strings.
-- Qualify every object with the crate's schema (shell.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE shell.inbox_item (
    id uuid PRIMARY KEY,
    recipient_id uuid NOT NULL REFERENCES identity."user" (id),
    type_id text NOT NULL,
    class text NOT NULL,
    severity text NOT NULL,
    subject_ref text NULL,
    subject_id uuid NULL REFERENCES graph.entity (id),
    source_ref text NULL,
    source_event_id uuid NULL,
    actor jsonb NOT NULL,
    title text NOT NULL,
    body_md text NOT NULL DEFAULT '',
    group_key text NULL,
    dedupe_key text NULL,
    primary_action text NOT NULL,
    lifecycle text NOT NULL,
    state text NOT NULL DEFAULT 'open',
    snoozed_until timestamptz NULL,
    seen_at timestamptz NULL,
    due_at timestamptz NULL,
    resolved_reason text NULL,
    overflow boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT inbox_item_type_id_check CHECK (type_id ~ '^[a-z][a-z0-9_]*\.[a-z][a-z0-9_]*$'),
    CONSTRAINT inbox_item_class_check CHECK (
        class IN ('assignment', 'mention', 'review_request', 'action_item', 'decision_due', 'alert')
    ),
    CONSTRAINT inbox_item_severity_check CHECK (severity IN ('info', 'warn', 'bad')),
    CONSTRAINT inbox_item_primary_action_check CHECK (
        primary_action IN ('open', 'review', 'reply', 'create_task', 'custom')
    ),
    CONSTRAINT inbox_item_lifecycle_check CHECK (lifecycle IN ('event', 'condition')),
    CONSTRAINT inbox_item_state_check CHECK (state IN ('open', 'snoozed', 'done', 'resolved')),
    CONSTRAINT inbox_item_title_check CHECK (char_length(title) BETWEEN 1 AND 300),
    CONSTRAINT inbox_item_body_md_check CHECK (octet_length(body_md) <= 2048),
    CONSTRAINT inbox_item_snoozed_until_check CHECK (state <> 'snoozed' OR snoozed_until IS NOT NULL)
);

CREATE INDEX inbox_item_recipient_idx ON shell.inbox_item (recipient_id, state, class, created_at DESC);
CREATE UNIQUE INDEX inbox_item_dedupe_idx ON shell.inbox_item (recipient_id, type_id, dedupe_key)
    WHERE state IN ('open', 'snoozed') AND dedupe_key IS NOT NULL;
CREATE INDEX inbox_item_snoozed_until_idx ON shell.inbox_item (snoozed_until) WHERE state = 'snoozed';
CREATE INDEX inbox_item_subject_idx ON shell.inbox_item (subject_ref, type_id)
    WHERE state IN ('open', 'snoozed');
CREATE INDEX inbox_item_rate_idx ON shell.inbox_item (recipient_id, type_id, created_at);

-- One row per describer occurrence that was processed, whether it created an item, updated one
-- through its dedupe key or was folded into another (plan D5, D7). `item_id` has no foreign key:
-- retention deletes items and sets it to null.
CREATE TABLE shell.inbox_occurrence (
    event_id uuid NOT NULL,
    recipient_id uuid NOT NULL REFERENCES identity."user" (id),
    type_id text NOT NULL,
    subject_id uuid NULL REFERENCES graph.entity (id),
    item_id uuid NULL,
    folded boolean NOT NULL DEFAULT false,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (event_id, recipient_id, type_id)
);

CREATE INDEX inbox_occurrence_folded_item_idx ON shell.inbox_occurrence (item_id) WHERE folded;

CREATE TABLE shell.comment (
    id uuid PRIMARY KEY,
    subject_id uuid NOT NULL REFERENCES graph.entity (id),
    subject_ref text NOT NULL,
    parent_id uuid NULL,
    anchor jsonb NULL,
    body_md text NOT NULL,
    author_user_id uuid NOT NULL REFERENCES identity."user" (id),
    author_via jsonb NULL,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    edited_at timestamptz NULL,
    deleted_at timestamptz NULL,
    imported jsonb NULL,
    CONSTRAINT comment_body_md_check CHECK (octet_length(body_md) <= 65536),
    CONSTRAINT comment_parent_check CHECK (parent_id IS NULL OR parent_id <> id),
    CONSTRAINT comment_deleted_body_check CHECK (deleted_at IS NULL OR body_md = ''),
    CONSTRAINT comment_version_check CHECK (version >= 1)
);

CREATE INDEX comment_subject_idx ON shell.comment (subject_id, created_at, id);
CREATE INDEX comment_parent_idx ON shell.comment (parent_id) WHERE parent_id IS NOT NULL;

CREATE TABLE shell.saved_view (
    id uuid PRIMARY KEY,
    collection text NOT NULL,
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    shared boolean NOT NULL DEFAULT false,
    name text NOT NULL,
    query jsonb NOT NULL,
    layout jsonb NOT NULL DEFAULT '{}',
    rank bigint NOT NULL DEFAULT 0,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT saved_view_collection_check CHECK (collection ~ '^[a-z][a-z0-9_]{0,63}$'),
    CONSTRAINT saved_view_name_check CHECK (char_length(name) BETWEEN 1 AND 120),
    CONSTRAINT saved_view_layout_check CHECK (octet_length(layout::text) <= 16384),
    CONSTRAINT saved_view_version_check CHECK (version >= 1)
);

CREATE INDEX saved_view_owner_idx ON shell.saved_view (collection, owner_id);
CREATE INDEX saved_view_shared_idx ON shell.saved_view (collection) WHERE shared;

-- `time_zone` null means identity's; `working_days` are ISO weekdays (1 = Monday).
CREATE TABLE shell.user_pref (
    user_id uuid PRIMARY KEY REFERENCES identity."user" (id),
    theme text NOT NULL DEFAULT 'system',
    single_key_shortcuts boolean NOT NULL DEFAULT true,
    time_zone text NULL,
    working_days bigint[] NOT NULL DEFAULT '{1,2,3,4,5}',
    digest_time time NOT NULL DEFAULT '08:30',
    quiet_hours jsonb NULL,
    recent_refs text[] NOT NULL DEFAULT '{}',
    version bigint NOT NULL DEFAULT 1,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT user_pref_theme_check CHECK (theme IN ('system', 'light', 'dark')),
    CONSTRAINT user_pref_working_days_check CHECK (working_days <@ ARRAY[1, 2, 3, 4, 5, 6, 7]::bigint[]),
    CONSTRAINT user_pref_recent_refs_check CHECK (cardinality(recent_refs) <= 50),
    CONSTRAINT user_pref_version_check CHECK (version >= 1)
);

CREATE TABLE shell.notification_pref (
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    type_or_class text NOT NULL,
    channel text NOT NULL,
    enabled boolean NOT NULL,
    PRIMARY KEY (user_id, type_or_class, channel),
    CONSTRAINT notification_pref_channel_check CHECK (
        channel IN ('in_app', 'email_immediate', 'email_digest', 'push', 'slack')
    ),
    CONSTRAINT notification_pref_in_app_check CHECK (channel <> 'in_app' OR enabled)
);

-- The dedupe table of the shell's consumers (module author guide, section 4).
CREATE TABLE shell.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);
