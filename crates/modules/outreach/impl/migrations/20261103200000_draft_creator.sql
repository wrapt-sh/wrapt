-- draft_creator: which agent source (thread or loop run, `pat`, `person`) filed the draft, so
-- `outreach.drafts` returns the caller's own drafts only. Format `<source>:<user id>`, as the
-- Campaigns agent request key. Rows seeded before this column have an empty key and belong to
-- no caller.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE outreach.draft ADD COLUMN creator_key text NOT NULL DEFAULT '';
-- The table is new in this release and empty: a plain index build blocks nothing.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX draft_creator_created ON outreach.draft (creator_key, created_at DESC, id DESC)
    WHERE creator_key <> '';
