-- merge_move: what each merge the Directory performed moved in Meetings (ADR-0126 section 8, DR5b).
-- One row per participant, company link or coalesced link a merge changed or deleted: the merge
-- record's id, the table, the row's id, the before-image of the columns the merge changed (the
-- whole row when it was folded into another or deleted; for a folded link both rows' counts) and
-- the post-merge value, so an undo reverses only what the merge changed. Ids, keys, counts and
-- flags only: no names or addresses. `(merge_record_id, table_name, meeting_id, row_id)` is the
-- key (a company's key is the same row id in every meeting it is linked to), so a replayed event
-- or a reconciler pass logs nothing twice. Kept 90 days (the retention rule
-- `meetings.merge_move`); a legal hold on the meeting or on either merged record keeps the rows.
-- `directory_merged_state` is the reconciler's watermark: one row with the `(at, id)` of the last
-- merge record it handled. Expand-only: the previous binary never reads or writes either table.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS meetings.merge_move (
    merge_record_id uuid NOT NULL,
    table_name text NOT NULL CHECK (table_name IN ('participant', 'meeting_company')),
    row_id text NOT NULL,
    meeting_id uuid NOT NULL,
    entity_ids uuid[] NOT NULL DEFAULT '{}',
    action text NOT NULL CHECK (action IN ('repointed', 'coalesced', 'deleted', 'completed')),
    before jsonb NOT NULL,
    after jsonb,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (merge_record_id, table_name, meeting_id, row_id)
);
CREATE INDEX IF NOT EXISTS merge_move_at ON meetings.merge_move (at);

CREATE TABLE IF NOT EXISTS meetings.directory_merged_state (
    name text PRIMARY KEY,
    after_at timestamptz,
    after_id uuid,
    updated_at timestamptz NOT NULL DEFAULT now()
);
