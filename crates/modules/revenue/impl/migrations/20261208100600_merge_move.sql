-- merge_move: what each merge the Directory performed moved in Revenue (ADR-0126 section 8, DR5b).
-- One row per customer link, account-company row or candidate a merge re-pointed or deleted: the
-- merge record's id, the table, the row's id, the before-image of the columns the merge changed
-- (the whole row when it was deleted) and the post-merge value or the new row's id, so an undo
-- reverses only what the merge changed. Ids, keys and statuses only: no names. A row about a
-- customer's link or candidate names the Stripe customer, so the erasure of that customer deletes
-- it. `(merge_record_id, table_name, row_id)` is the key, so a replayed event or a reconciler pass
-- logs nothing twice. Kept 90 days (the retention rule `revenue.merge_move`); a legal hold on
-- either merged company keeps the rows. `directory_merged_state` is the reconciler's watermark.
-- Expand-only: the previous binary never reads or writes either table.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS revenue.merge_move (
    merge_record_id uuid NOT NULL,
    table_name text NOT NULL CHECK (table_name IN ('customer_link', 'account_company', 'link_suggestion')),
    row_id text NOT NULL,
    source_id uuid,
    stripe_customer_id text,
    entity_ids uuid[] NOT NULL DEFAULT '{}',
    action text NOT NULL CHECK (action IN ('repointed', 'deleted')),
    before jsonb NOT NULL,
    after jsonb,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (merge_record_id, table_name, row_id)
);
CREATE INDEX IF NOT EXISTS merge_move_at ON revenue.merge_move (at);
CREATE INDEX IF NOT EXISTS merge_move_customer ON revenue.merge_move (source_id, stripe_customer_id) WHERE stripe_customer_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS revenue.directory_merged_state (
    name text PRIMARY KEY,
    after_at timestamptz,
    after_id uuid,
    updated_at timestamptz NOT NULL DEFAULT now()
);
