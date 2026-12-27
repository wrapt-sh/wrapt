-- meeting_project: the other projects a meeting is shared with (ADR-0112, PJ4S). The meeting keeps
-- its one home project in `meeting.project_id`; a row here lets the members of `project_id` read it.
-- This table is the source of truth; `meeting.shared_project_ids` and `graph.entity.shared_project_ids`
-- mirror it (written only by `share.rs`, repaired by `meetings.shared_projects_sync`).
-- Expand step only: a new table nothing in the previous binary (N-1) reads or writes.
-- `project_id` is a soft reference (a project that is archived or removed has its rows deleted by
-- the archive consumer). Qualify every object with the crate's schema (meetings.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE meetings.meeting_project (
    meeting_id uuid NOT NULL REFERENCES meetings.meeting (id) ON DELETE CASCADE,
    project_id uuid NOT NULL,
    shared_by uuid NOT NULL,
    shared_at timestamptz NOT NULL,
    PRIMARY KEY (meeting_id, project_id)
);
CREATE INDEX meeting_project_project_id_idx ON meetings.meeting_project (project_id);
