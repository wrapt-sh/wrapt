-- page_share: one page shared with one person (PRD-02 NTS-FR-91, ADR-0009 "Amendment 2026-12-20").
-- `id` is a membership set of its own: the pages it reaches (the page and its live sub-pages) list
-- it in `acl_principals`, and Notes' membership provider gives it to `user_id`. Removing the row
-- and the id from the pages happens in one transaction. Rows go with the page.
-- It carries the purge fence's statement guard like every other Notes table. Expand only: an older
-- release neither reads nor writes it, and it never rewrites the ACL of a page it only edits
-- (ADR-0003, N-1).
-- Qualify every object with the crate's schema (notes.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE notes.page_share (
    id uuid PRIMARY KEY,
    note_id uuid NOT NULL REFERENCES notes.note (id) ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    role text NOT NULL CHECK (role IN ('viewer', 'commenter', 'editor')),
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    CONSTRAINT page_share_person UNIQUE (note_id, user_id)
);

CREATE INDEX page_share_user ON notes.page_share (user_id);

CREATE TRIGGER purge_fence_guard_page_share BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.page_share
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
