-- Attribution storage on persons (DT5c D2, PRD-06 WEB-FR-33, ADR-0068 "Attribution on persons"):
-- the rest of the first touch and the last non-direct touch, derived from sessions by the
-- harness-analytics touch refresh (same version as the person row, never pushed from Postgres).
-- A person without a counted session keeps the defaults: empty strings and NULL times.
ALTER TABLE ${analytics}.persons
    ADD COLUMN IF NOT EXISTS first_touch_medium LowCardinality(String),
    ADD COLUMN IF NOT EXISTS first_touch_landing String,
    ADD COLUMN IF NOT EXISTS first_touch_click_id_type LowCardinality(String),
    ADD COLUMN IF NOT EXISTS first_touch_at Nullable(DateTime64(3, 'UTC')),
    ADD COLUMN IF NOT EXISTS last_touch_channel LowCardinality(String),
    ADD COLUMN IF NOT EXISTS last_touch_source String,
    ADD COLUMN IF NOT EXISTS last_touch_medium LowCardinality(String),
    ADD COLUMN IF NOT EXISTS last_touch_campaign String,
    ADD COLUMN IF NOT EXISTS last_touch_landing String,
    ADD COLUMN IF NOT EXISTS last_touch_click_id_type LowCardinality(String),
    ADD COLUMN IF NOT EXISTS last_touch_at Nullable(DateTime64(3, 'UTC'));
