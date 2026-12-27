-- create_meetings: every table of CC2 plan D2 (meetings, captures, transcripts, insights, action
-- items, topics, calendar cache, dedupe state). Standard columns follow ADR-0003; the ACL columns
-- follow Tasks (visibility, acl_principals + GIN, data_class); enums are text + CHECK.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE meetings.series (
    id uuid PRIMARY KEY,
    ical_uid text NOT NULL UNIQUE,
    master_event_id text,
    title text NOT NULL DEFAULT '',
    organiser_email text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE meetings.meeting (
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
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 255),
    source_event_id text,
    ical_uid text,
    original_start timestamptz,
    series_id uuid REFERENCES meetings.series (id),
    platform text NOT NULL DEFAULT 'unknown' CHECK (platform IN ('meet', 'zoom', 'other', 'unknown')),
    conference_key text,
    join_url_enc bytea,
    scheduled_start timestamptz,
    scheduled_end timestamptz,
    actual_start timestamptz,
    actual_end timestamptz,
    timezone text,
    organiser_email text,
    owner_user_id uuid REFERENCES identity."user" (id),
    hosted_by_us boolean NOT NULL DEFAULT true,
    kind text NOT NULL DEFAULT 'internal' CHECK (kind IN ('internal', 'external')),
    category text NOT NULL DEFAULT 'unknown' CHECK (category IN
        ('company_wide', 'one_on_one', 'team', 'candidate', 'unknown')),
    category_manual boolean NOT NULL DEFAULT false,
    record_decision text NOT NULL DEFAULT 'import' CHECK (record_decision IN
        ('import', 'import_private', 'skip')),
    decision_reason text CHECK (decision_reason IN
        ('private_event', 'opt_out_marker', 'one_on_one', 'manual_skip', 'declined',
         'objection', 'hosted_by_others')),
    decision_by uuid REFERENCES identity."user" (id),
    status text NOT NULL DEFAULT 'awaiting_notes' CHECK (status IN
        ('scheduled', 'awaiting_notes', 'imported', 'cancelled')),
    held_at timestamptz,
    held_evidence text CHECK (held_evidence IN ('capture', 'calendar')),
    created_from text NOT NULL CHECK (created_from IN ('calendar', 'granola')),
    primary_capture_id uuid,
    insights_state text NOT NULL DEFAULT 'none' CHECK (insights_state IN
        ('none', 'awaiting_classification', 'queued', 'running', 'done', 'failed',
         'waiting_eu_route')),
    processing_generation bigint NOT NULL DEFAULT 0,
    merged_into uuid REFERENCES meetings.meeting (id),
    CONSTRAINT meeting_merge_not_self_check CHECK (merged_into IS NULL OR merged_into <> id)
);

CREATE UNIQUE INDEX meeting_source_event_live ON meetings.meeting (source_event_id)
    WHERE merged_into IS NULL;
CREATE INDEX meeting_acl ON meetings.meeting USING gin (acl_principals);
CREATE INDEX meeting_start ON meetings.meeting (scheduled_start DESC, id) WHERE merged_into IS NULL;
CREATE INDEX meeting_ical ON meetings.meeting (ical_uid, original_start) WHERE ical_uid IS NOT NULL;
CREATE INDEX meeting_conference ON meetings.meeting (conference_key) WHERE conference_key IS NOT NULL;
CREATE INDEX meeting_series ON meetings.meeting (series_id) WHERE series_id IS NOT NULL;
CREATE INDEX meeting_owner ON meetings.meeting (owner_user_id) WHERE owner_user_id IS NOT NULL;
CREATE INDEX meeting_merged ON meetings.meeting (merged_into) WHERE merged_into IS NOT NULL;

CREATE TABLE meetings.participant (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    display_name text NOT NULL DEFAULT '',
    email text,
    user_id uuid REFERENCES identity."user" (id),
    internal boolean NOT NULL DEFAULT false,
    role text NOT NULL DEFAULT 'attendee' CHECK (role IN ('organiser', 'invitee', 'attendee')),
    response text NOT NULL DEFAULT 'unknown' CHECK (response IN
        ('accepted', 'declined', 'tentative', 'needs_action', 'unknown')),
    attended boolean NOT NULL DEFAULT false,
    is_room boolean NOT NULL DEFAULT false,
    CONSTRAINT participant_email_lower_check CHECK (email IS NULL OR email = lower(email))
);
CREATE UNIQUE INDEX participant_meeting_email ON meetings.participant (meeting_id, email)
    WHERE email IS NOT NULL;
CREATE INDEX participant_meeting ON meetings.participant (meeting_id);
CREATE INDEX participant_user ON meetings.participant (user_id) WHERE user_id IS NOT NULL;
CREATE INDEX participant_email ON meetings.participant (email) WHERE email IS NOT NULL;

CREATE TABLE meetings.capture (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    provider text NOT NULL CHECK (provider IN ('granola')),
    provider_ref text NOT NULL CHECK (provider_ref = lower(provider_ref)),
    owner_email text,
    owner_user_id uuid REFERENCES identity."user" (id),
    note_created_at timestamptz,
    note_updated_at timestamptz,
    status text NOT NULL DEFAULT 'imported' CHECK (status IN
        ('imported', 'failed', 'removed', 'skipped')),
    failure_reason text,
    summary_md text,
    summary_edited_md text,
    summary_edited_by uuid REFERENCES identity."user" (id),
    summary_edited_at timestamptz,
    web_url text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT capture_provider_ref_unique UNIQUE (provider, provider_ref)
);
CREATE INDEX capture_meeting ON meetings.capture (meeting_id);

CREATE TABLE meetings.capture_event (
    id uuid PRIMARY KEY,
    capture_id uuid NOT NULL REFERENCES meetings.capture (id),
    status text NOT NULL CHECK (status IN ('imported', 'failed', 'removed', 'skipped')),
    reason text,
    at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX capture_event_capture ON meetings.capture_event (capture_id, at);

CREATE TABLE meetings.transcript (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    capture_id uuid NOT NULL REFERENCES meetings.capture (id),
    version bigint NOT NULL CHECK (version >= 1),
    provider text NOT NULL DEFAULT 'granola' CHECK (provider IN ('granola')),
    content_hash text NOT NULL,
    started_at timestamptz,
    is_current boolean NOT NULL DEFAULT true,
    workflow_run_id uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (capture_id, version)
);
CREATE UNIQUE INDEX transcript_current ON meetings.transcript (capture_id) WHERE is_current;
CREATE INDEX transcript_meeting ON meetings.transcript (meeting_id);

CREATE TABLE meetings.transcript_speaker (
    id uuid PRIMARY KEY,
    transcript_id uuid NOT NULL REFERENCES meetings.transcript (id),
    label text NOT NULL,
    participant_id uuid REFERENCES meetings.participant (id),
    display_override text,
    rule text NOT NULL DEFAULT 'other' CHECK (rule IN
        ('granola_me', 'granola_name', 'label', 'microphone', 'other')),
    UNIQUE (transcript_id, label)
);

CREATE TABLE meetings.transcript_segment (
    transcript_id uuid NOT NULL REFERENCES meetings.transcript (id),
    seq bigint NOT NULL,
    speaker_id uuid REFERENCES meetings.transcript_speaker (id),
    start_ms bigint NOT NULL CHECK (start_ms >= 0),
    end_ms bigint NOT NULL,
    text text NOT NULL,
    rule text NOT NULL DEFAULT 'other' CHECK (rule IN
        ('granola_me', 'granola_name', 'label', 'microphone', 'other')),
    PRIMARY KEY (transcript_id, seq),
    CONSTRAINT transcript_segment_span_check CHECK (end_ms >= start_ms)
);

CREATE TABLE meetings.process_run (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    generation bigint NOT NULL,
    transcript_id uuid NOT NULL REFERENCES meetings.transcript (id),
    reason text NOT NULL,
    request_key text,
    run_id uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (meeting_id, generation)
);
CREATE UNIQUE INDEX process_run_request ON meetings.process_run (meeting_id, request_key)
    WHERE request_key IS NOT NULL;

CREATE TABLE meetings.insight_run (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    transcript_id uuid NOT NULL REFERENCES meetings.transcript (id),
    generation bigint NOT NULL DEFAULT 0,
    pass text NOT NULL CHECK (pass IN ('insights', 'topics')),
    prompt_version text NOT NULL,
    model text,
    ai_call_id uuid,
    status text NOT NULL CHECK (status IN ('running', 'succeeded', 'failed')),
    error_code text,
    input_tokens bigint,
    output_tokens bigint,
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);
CREATE INDEX insight_run_meeting ON meetings.insight_run (meeting_id, started_at DESC);

CREATE TABLE meetings.chapter (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    transcript_id uuid NOT NULL REFERENCES meetings.transcript (id),
    seq bigint NOT NULL,
    title text NOT NULL,
    start_ms bigint NOT NULL CHECK (start_ms >= 0),
    summary text,
    UNIQUE (transcript_id, seq)
);
CREATE INDEX chapter_meeting ON meetings.chapter (meeting_id);

CREATE TABLE meetings.decision (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    text text NOT NULL,
    evidence_spans jsonb NOT NULL DEFAULT '[]',
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'dismissed', 'superseded')),
    edited boolean NOT NULL DEFAULT false,
    origin_run_id uuid REFERENCES meetings.insight_run (id),
    confirmed_run_ids uuid[] NOT NULL DEFAULT '{}',
    dismiss_reason text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX decision_meeting ON meetings.decision (meeting_id);

CREATE TABLE meetings.action_item (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    text text NOT NULL,
    suggested_owner_user_id uuid REFERENCES identity."user" (id),
    owner_basis text,
    owner_side text NOT NULL DEFAULT 'internal' CHECK (owner_side IN ('internal', 'external', 'unknown')),
    due_date date,
    due_phrase text,
    kind_hint text,
    evidence_spans jsonb NOT NULL DEFAULT '[]',
    state text NOT NULL DEFAULT 'suggested' CHECK (state IN
        ('suggested', 'accepted', 'dismissed', 'superseded', 'external')),
    task_id uuid,
    task_ref text,
    edited_fields text[] NOT NULL DEFAULT '{}',
    origin_run_id uuid REFERENCES meetings.insight_run (id),
    confirmed_run_ids uuid[] NOT NULL DEFAULT '{}',
    dismiss_reason text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX action_item_meeting ON meetings.action_item (meeting_id);
CREATE INDEX action_item_task ON meetings.action_item (task_id) WHERE task_id IS NOT NULL;
CREATE INDEX action_item_owner ON meetings.action_item (suggested_owner_user_id, state);

CREATE TABLE meetings.topic (
    id uuid PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('theme', 'free')),
    slug text NOT NULL,
    name text NOT NULL,
    description text NOT NULL DEFAULT '',
    position bigint NOT NULL DEFAULT 0,
    archived_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX topic_slug ON meetings.topic (kind, slug);

CREATE TABLE meetings.meeting_topic (
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    topic_id uuid NOT NULL REFERENCES meetings.topic (id),
    run_id uuid REFERENCES meetings.insight_run (id),
    PRIMARY KEY (meeting_id, topic_id)
);
CREATE INDEX meeting_topic_topic ON meetings.meeting_topic (topic_id);

CREATE TABLE meetings.feedback (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    subject_kind text NOT NULL CHECK (subject_kind IN ('decision', 'action_item', 'summary', 'chapter')),
    subject_id uuid,
    action text NOT NULL CHECK (action IN ('edited', 'dismissed')),
    reason text,
    note text,
    user_id uuid REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX feedback_meeting ON meetings.feedback (meeting_id);

CREATE TABLE meetings.calendar_event (
    id uuid PRIMARY KEY,
    owner_user_id uuid NOT NULL REFERENCES identity."user" (id),
    event_id text NOT NULL,
    ical_uid text,
    recurring_event_id text,
    original_start timestamptz,
    status text NOT NULL DEFAULT 'confirmed',
    visibility text,
    minimized boolean NOT NULL DEFAULT false,
    starts_at timestamptz,
    ends_at timestamptz,
    timezone text,
    title text,
    organiser_email text,
    attendees jsonb NOT NULL DEFAULT '[]',
    conference_key text,
    join_url_enc bytea,
    etag text,
    updated timestamptz,
    listing_id text,
    UNIQUE (owner_user_id, event_id)
);
CREATE INDEX calendar_event_event ON meetings.calendar_event (event_id);
CREATE INDEX calendar_event_ical ON meetings.calendar_event (ical_uid, original_start)
    WHERE ical_uid IS NOT NULL;

CREATE TABLE meetings.calendar_event_link (
    calendar_event_id uuid PRIMARY KEY REFERENCES meetings.calendar_event (id),
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id)
);
CREATE INDEX calendar_event_link_meeting ON meetings.calendar_event_link (meeting_id);

CREATE TABLE meetings.note_sync (
    note_id text PRIMARY KEY,
    seen_version bigint NOT NULL,
    imported_version bigint,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE meetings.processed_event (
    consumer text NOT NULL,
    event_id uuid NOT NULL,
    processed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (consumer, event_id)
);

CREATE TABLE meetings.user_pref (
    user_id uuid PRIMARY KEY REFERENCES identity."user" (id),
    connect_calendar_prompted_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now()
);
