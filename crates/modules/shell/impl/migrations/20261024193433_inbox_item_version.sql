-- UI4: lifecycle versions and the state a user's done or snooze may restore.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE shell.inbox_item
    ADD COLUMN version bigint NOT NULL DEFAULT 1,
    ADD COLUMN prior_state text NULL,
    ADD COLUMN prior_snoozed_until timestamptz NULL,
    ADD COLUMN prior_seen_at timestamptz NULL;

ALTER TABLE shell.inbox_item
    ADD CONSTRAINT inbox_item_prior_state_check
    CHECK (prior_state IN ('open', 'snoozed')) NOT VALID;

-- UI4 requires one atomic migration. This column is new and nullable, so every existing row
-- already satisfies the CHECK. Validation shares the DDL lock; statement_timeout bounds its
-- scan. Keep the exception on this statement only, rather than changing the lint configuration.
ALTER TABLE shell.inbox_item
    -- squawk-ignore constraint-missing-not-valid
    VALIDATE CONSTRAINT inbox_item_prior_state_check;
