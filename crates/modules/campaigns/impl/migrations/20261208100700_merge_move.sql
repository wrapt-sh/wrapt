-- merge_move: what each person merge the Directory performed moved in Campaigns (ADR-0126
-- section 8, DR5b). One row per lead link, person redirect, partner, partner history row,
-- feedback row or tracked link a merge moved, coalesced, retracted, redirected, created or
-- deleted: the merge record's id, the table, the row's id, the before-image (the whole row when a
-- partner or a lead link is folded into another or deleted) and the post-merge image, so an undo
-- reverses only what the merge changed. `person_keys` names the two merged people (what erasure
-- deletes by); `campaign_id` is the campaign the row belongs to (a legal hold on it keeps the
-- row). `(merge_record_id, table_name, row_id)` is the key, so a replayed event or a reconciler
-- pass logs nothing twice. Kept 90 days (the retention rule `campaigns.merge_move`).
-- `directory_merged_state` is the reconciler's watermark.
-- Expand-only: the previous binary never reads or writes either table.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS campaigns.merge_move (
    merge_record_id uuid NOT NULL,
    table_name text NOT NULL CHECK (table_name IN
        ('lead_link', 'person_redirect', 'partner', 'partner_event', 'partner_feedback', 'tracked_link')),
    row_id text NOT NULL,
    campaign_id uuid,
    person_keys text[] NOT NULL DEFAULT '{}',
    action text NOT NULL CHECK (action IN
        ('moved', 'coalesced', 'retracted', 'redirected', 'created', 'deleted')),
    before jsonb,
    after jsonb,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (merge_record_id, table_name, row_id)
);
CREATE INDEX IF NOT EXISTS merge_move_at ON campaigns.merge_move (at);
CREATE INDEX IF NOT EXISTS merge_move_person_keys ON campaigns.merge_move USING gin (person_keys);

CREATE TABLE IF NOT EXISTS campaigns.directory_merged_state (
    name text PRIMARY KEY,
    after_at timestamptz,
    after_id uuid,
    updated_at timestamptz NOT NULL DEFAULT now()
);
