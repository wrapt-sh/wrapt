SET lock_timeout = '5s';
SET statement_timeout = '60s';
-- ADR-0112 contract step (PJ8h-2): drop the global unique on `revenue.source.key`. Release 1
-- (PJ8h) already moved every lookup and the seed to `(project_id, key)`, and the key
-- is unique per project through `source_project_key`; the warehouse identity is unique through
-- `source_warehouse_id_key`. Rows are untouched; the drop is a catalog change that takes ACCESS
-- EXCLUSIVE only for an instant, bounded by the lock timeout above.
-- squawk-ignore ban-drop-constraint
ALTER TABLE revenue.source DROP CONSTRAINT source_key_key;
