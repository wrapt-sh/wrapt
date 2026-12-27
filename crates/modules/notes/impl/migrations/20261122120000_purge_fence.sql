-- purge_fence: the quiesce row and the write guard of the plugin purge (PL7, ADR-0115, plan T2).
-- One row. The purge handler sets `purging_since` first, taking the row FOR UPDATE, which waits
-- for every in-flight writer: a statement-level trigger on each other Notes table reads the row
-- FOR SHARE (held to the end of the writer's transaction) and refuses the write while it is set.
-- A transaction that set the transaction-local `notes.fence_exempt` to 'on' (C15 erasure,
-- retention cleanup, the purge's own deletes, the collaboration leader's upkeep) skips the check
-- and takes no lock, so a failed purge never blocks personal-data erasure. `enable` clears the
-- row. Expand only: a release without the trigger neither reads the table nor is affected unless
-- a purge ran (ADR-0003, N-1). Triggers and function go with the schema at the contract step.
-- Qualify every object with the crate's schema (notes.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE notes.purge_fence (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    purging_since timestamptz,
    -- Set by the purge handler as its last step and never cleared: a purged Notes has no
    -- collaboration leader, so a restart recreates no row (ADR-0115).
    purged boolean NOT NULL DEFAULT false
);

INSERT INTO notes.purge_fence (id, purging_since) VALUES (true, NULL);

CREATE FUNCTION notes.purge_fence_guard() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    fenced boolean;
BEGIN
    IF current_setting('notes.fence_exempt', true) = 'on' THEN
        RETURN NULL;
    END IF;
    SELECT purging_since IS NOT NULL INTO fenced FROM notes.purge_fence WHERE id FOR SHARE;
    IF fenced THEN
        RAISE EXCEPTION 'notes is being purged' USING ERRCODE = '55000';
    END IF;
    RETURN NULL;
END
$$;

CREATE TRIGGER purge_fence_guard_space BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.space
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_space_member BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.space_member
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_note BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.note
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_doc_update BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.doc_update
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_doc_snapshot BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.doc_snapshot
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_doc_client BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.doc_client
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_collab_leader BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.collab_leader
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_doc_request BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.doc_request
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_projection BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.projection
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_projection_history BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.projection_history
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_version BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.version
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_agent_edit BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.agent_edit
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_apply_ledger BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.apply_ledger
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_processed_event BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.processed_event
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_create_request BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.create_request
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
CREATE TRIGGER purge_fence_guard_tool_request BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON notes.tool_request
    FOR EACH STATEMENT EXECUTE FUNCTION notes.purge_fence_guard();
