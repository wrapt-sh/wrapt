-- source_warehouse_id: expand step of ADR-0112 "PJ8h notes" (ADR-0003). `warehouse_id` is the immutable identity of a
-- source in the warehouse (ClickHouse `source_id`), the archive prefix, jobs and the ledger. The user-facing `key`
-- becomes a project-local label; the warehouse no longer depends on it being unique.
--
-- Every existing source gets `warehouse_id = key`, so no ClickHouse row, archive object, job or number changes.
-- New sources get the bare key when no source holds it, else `key || '_' || <uuid without dashes>` (the key regex
-- limits the key, not the suffix; the uuid makes the value unique). A BEFORE INSERT trigger allocates it for inserts
-- that name no value (the previous binary, N-1, and the connect flow), under a per-key advisory lock so concurrent
-- creates of one key never read the same free value. The unique index is built in the next file, CONCURRENTLY.
-- The table holds a handful of rows, so the backfill UPDATE and SET NOT NULL are short under the lock; the file is one
-- transaction and refuses whole when a lock cannot be had in 5 s.
-- squawk-ignore-file adding-not-nullable-field
-- Qualify every object with the crate's schema (revenue.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

ALTER TABLE revenue.source ADD COLUMN warehouse_id text;

CREATE FUNCTION revenue.source_warehouse_id_default() RETURNS trigger
LANGUAGE plpgsql AS $fn$
BEGIN
    IF NEW.warehouse_id IS NULL THEN
        PERFORM pg_advisory_xact_lock(hashtext('revenue.warehouse_id:' || NEW.key));
        IF EXISTS (SELECT 1 FROM revenue.source s WHERE s.warehouse_id = NEW.key) THEN
            NEW.warehouse_id := NEW.key || '_' || replace(NEW.id::text, '-', '');
        ELSE
            NEW.warehouse_id := NEW.key;
        END IF;
    END IF;
    RETURN NEW;
END
$fn$;

CREATE TRIGGER source_warehouse_id_default
BEFORE INSERT ON revenue.source
FOR EACH ROW EXECUTE FUNCTION revenue.source_warehouse_id_default();

UPDATE revenue.source SET warehouse_id = key WHERE warehouse_id IS NULL;
ALTER TABLE revenue.source ALTER COLUMN warehouse_id SET NOT NULL;
