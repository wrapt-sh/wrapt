-- Where the reconciler of the merges the Directory performed stopped (ADR-0126 section 8, DR5b):
-- one row with the `(at, id)` watermark of the last merge record it handled, so a run continues
-- after the last committed batch. Cursors and timestamps only, no personal data. Expand-only: the
-- previous binary never reads or writes it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS crm.directory_merged_state (
    name text PRIMARY KEY,
    after_at timestamptz,
    after_id uuid,
    updated_at timestamptz NOT NULL DEFAULT now()
);
