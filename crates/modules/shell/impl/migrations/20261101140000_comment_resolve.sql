-- Resolved state of a comment thread (Boards BD4b, ADR-0090 note of 2026-11-01): a root comment
-- can be closed and reopened; replies never carry it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE shell.comment
    ADD COLUMN resolved_at timestamptz NULL,
    ADD COLUMN resolved_by uuid NULL,
    ADD CONSTRAINT comment_resolved_by_fkey FOREIGN KEY (resolved_by) REFERENCES identity."user" (id) NOT VALID,
    ADD CONSTRAINT comment_resolved_root_check CHECK (
        (resolved_at IS NULL AND resolved_by IS NULL)
        OR (resolved_at IS NOT NULL AND resolved_by IS NOT NULL AND parent_id IS NULL)
    ) NOT VALID;
