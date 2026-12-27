-- capture_content_kept: a capture whose note later left Granola keeps the content it imported
-- (CC2a review B5, plan D10/D12, ADR-0047). `content_kept` is set when an imported capture
-- becomes `removed` or `failed`; such a meeting still has content for its ACL class and for retention until
-- the purge. The purge clears the flag.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.capture
    ADD COLUMN content_kept boolean NOT NULL DEFAULT false;

UPDATE meetings.capture c SET content_kept = true
WHERE c.status IN ('removed', 'failed')
  AND EXISTS (SELECT 1 FROM meetings.transcript t WHERE t.capture_id = c.id AND t.is_current);
