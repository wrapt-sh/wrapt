-- meeting_drafts_ledger: follow-up drafts an agent proposed and the meeting owner accepted (CC3
-- plan D15, PRD-03 section 9), and the C8 apply ledger of the two meetings.* proposal kinds.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A draft belongs to its meeting and is read through the meeting's ACL and class; it goes with the
-- meeting's content (skip, retention, delete, erasure).
CREATE TABLE meetings.meeting_draft (
    id uuid PRIMARY KEY,
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id),
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 255),
    body_md text NOT NULL CHECK (char_length(body_md) <= 20000),
    proposal_id uuid NOT NULL UNIQUE,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL
);
CREATE INDEX meeting_draft_meeting ON meetings.meeting_draft (meeting_id, created_at);

-- The proposal fence and result of the ApplyHandlers (ADR-0090 obligation 1).
CREATE TABLE meetings.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint NOT NULL DEFAULT 0,
    result jsonb,
    PRIMARY KEY (proposal_id, operation)
);
