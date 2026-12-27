-- Where the copy of the CRM's rows into the Directory stopped (ADR-0126, DR3): one row per kind of
-- entity with the last id handled, so a crash resumes after the last committed batch. Cursors and
-- timestamps only, no personal data. Expand-only: the previous binary never reads or writes it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS crm.directory_backfill (
    kind text PRIMARY KEY,
    after_id uuid,
    after_namespace text,
    after_account text,
    done_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now()
);
