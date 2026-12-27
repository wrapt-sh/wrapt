-- ledger_data_class: classify the call ledger by the data classes of the tool it forwarded
-- (PL8-3 D2). Expand only, own schema only.
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- `data_classes` are the classes of the approved tool at claim time, from the approved manifest
-- (never from what the plugin claims). `settled_at` is when the call became done, failed or
-- unknown. `result_redacted` is set when retention rewrote `result` to the minimal record the
-- shell needs; the row itself is never deleted, so replay protection stays.
ALTER TABLE plugins.service_call_ledger
    ADD COLUMN data_classes text[] NOT NULL DEFAULT '{}',
    ADD COLUMN settled_at timestamptz,
    ADD COLUMN result_redacted boolean NOT NULL DEFAULT false;

-- Rows from before this migration have unknown classes. Mark the ones that hold a result with the
-- sentinel class 'unclassified' so retention redacts them after the window like any classed row;
-- rows are never deleted, so replay protection stays (the redacted result still parses as Applied).
UPDATE plugins.service_call_ledger
SET data_classes = ARRAY['unclassified']
WHERE plugin_id IS NOT NULL AND result IS NOT NULL;
