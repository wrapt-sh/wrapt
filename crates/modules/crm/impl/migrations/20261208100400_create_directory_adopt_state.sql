-- Where the reconciler of the records the Directory created stopped (ADR-0126 section 15, DR5b):
-- one row with the `(updated_at, id)` watermark of the last Directory row it handled, so a run
-- continues after the last committed batch. Cursors and timestamps only, no personal data.
-- Expand-only: the previous binary never reads or writes it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS crm.directory_adopt_state (
    name text PRIMARY KEY,
    after_updated_at timestamptz,
    after_id uuid,
    updated_at timestamptz NOT NULL DEFAULT now()
);
