-- CC3a review M7: the version of the linked task (`subject.version`) behind `task_status`, so an
-- older task event replayed after a newer one is ignored (ADR-0006). Null: unknown, apply.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.action_item
    ADD COLUMN task_version bigint;
