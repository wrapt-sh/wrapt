-- The interface through which a plugin reaches Wrapt's shared tables.
--
-- Every function does what the function of the same name in `wrapt_foundation_v1` does, for the
-- plugin that is logged in: its comment there says what it takes and gives. The views `my_*` show
-- a plugin its own rows. The server's own code uses the same functions; it is not limited here,
-- because it checks before what each of its modules may do. They are written in PL/pgSQL because it
-- keeps their plans: a function in SQL that cannot be inlined is planned again on every call.
--
-- This schema only grows. A function here keeps its name, arguments and result; a breaking change
-- becomes `wrapt_api_v2`.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- What the plugin that is logged in may use, by the kinds of `wrapt_foundation_v1.plugin_right`.
-- NULL: no limit (the server itself).
CREATE FUNCTION wrapt_api_v1.my_rights(p_kind text) RETURNS text[]
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE WHEN o.id LIKE '@%' THEN NULL ELSE wrapt_foundation_v1._rights(o.id, p_kind) END
    FROM wrapt_foundation_v1.session_owner() AS o(id)
$$;

-- ---- Guards of files -----------------------------------------------------------------------

CREATE FUNCTION wrapt_api_v1.guard_shared(p_module text) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.guard_shared(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.fence_set(p_module text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.fence_set(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.fence_clear(p_module text, p_before timestamptz) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.fence_clear(NULL, $1, $2); END $$;

-- ---- Events, audit, history, records and links ---------------------------------------------

CREATE FUNCTION wrapt_api_v1.event_publish(p_events jsonb) RETURNS uuid[]
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.event_publish(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.event_drop_unpublished(p_module text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.event_drop_unpublished(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.audit_append(p_entry jsonb) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.audit_append(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.activity_last(p_event uuid, p_key text) RETURNS TABLE (id uuid, event_id uuid, occurred_at timestamptz, subject_id uuid, subject_ref text, related_ids uuid[], actor jsonb, actor_user_id uuid, kind text, data jsonb, summary text, notable boolean, coalesce_key text, visibility text, acl_principals uuid[], data_class text, data_classes text[])
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.activity_last(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.activity_add(p_event uuid, p_lines jsonb) RETURNS TABLE (line integer, id uuid, created boolean)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.activity_add(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.source_find(p_refs text[]) RETURNS TABLE (reference text, id uuid, via_alias boolean, survivor uuid)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.source_find($1); END $$;

CREATE FUNCTION wrapt_api_v1.source_resolve(p_ids uuid[], p_lock text) RETURNS TABLE (id uuid, prefix text, number bigint, external_key text, parent_id uuid, child_kind text, child_number bigint, parent_number bigint, module text, entity_type text, state text, merged_into uuid, visibility text, acl_principals uuid[], data_class text, data_classes text[], project_id uuid, shared_project_ids uuid[], openers text[])
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.source_resolve(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.key_next(p_prefix text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.key_next(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.entity_add(p_entity jsonb) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.entity_add(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.entity_set(p_ids uuid[], p_patch jsonb, p_origin jsonb) RETURNS uuid[]
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.entity_set(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.entity_project_set(p_ids uuid[], p_project uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.entity_project_set(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.entity_share_set(p_id uuid, p_projects uuid[], p_origin jsonb) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.entity_share_set(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.entity_openers_set(p_id uuid, p_openers text[], p_origin jsonb) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.entity_openers_set(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.entity_hold(p_ids uuid[], p_targets uuid[]) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.entity_hold(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.entity_state(p_ids uuid[], p_state text, p_origin jsonb) RETURNS TABLE (link_id uuid, from_id uuid, to_id uuid, kind text, source text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.entity_state(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.alias_add(p_alias text, p_id uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.alias_add(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.link_add(p_link jsonb, p_origin jsonb) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.link_add(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.link_remove(p_id uuid, p_origin jsonb) RETURNS TABLE (link_id uuid, from_id uuid, to_id uuid, kind text, source text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.link_remove(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.link_remove_between(p_from uuid, p_to uuid, p_kind text, p_source text, p_anchor_key text, p_origin jsonb) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.link_remove_between(NULL, $1, $2, $3, $4, $5, $6); END $$;

CREATE FUNCTION wrapt_api_v1.link_fk_set(p_from uuid, p_to uuid, p_kind text, p_field text, p_origin jsonb) RETURNS TABLE (op text, link_id uuid, to_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.link_fk_set(NULL, $1, $2, $3, $4, $5); END $$;

CREATE FUNCTION wrapt_api_v1.mention_set(p_from uuid, p_field text, p_add jsonb, p_remove jsonb, p_origin jsonb) RETURNS TABLE (op text, link_id uuid, to_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.mention_set(NULL, $1, $2, $3, $4, $5); END $$;

CREATE FUNCTION wrapt_api_v1.user_mention_set(p_id uuid, p_field text, p_users uuid[], p_origin jsonb) RETURNS TABLE (op text, user_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.user_mention_set(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.entity_merge(p_loser uuid, p_winner uuid, p_origin jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.entity_merge(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.entity_unmerge(p_loser uuid, p_winner uuid, p_trail jsonb, p_undo_until timestamptz, p_origin jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.entity_unmerge(NULL, $1, $2, $3, $4, $5); END $$;

-- ---- Consumers, search, jobs and workflows -------------------------------------------------

CREATE FUNCTION wrapt_api_v1.consumer_open(p_consumer text, p_from_now boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.consumer_open(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.consumer_batch(p_consumer text, p_types text[], p_modules text[], p_limit bigint) RETURNS TABLE (last_feed_seq bigint, state text, blocked_reason text, head bigint, seqs bigint[], scanned bigint, blocking bigint, gap_from bigint, gap_through bigint, gap_reported boolean)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.consumer_batch(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.consumer_events(p_seqs bigint[]) RETURNS TABLE (id uuid, occurred_at timestamptz, event_type text, schema_version smallint, actor jsonb, subject_ref text, subject_id uuid, subject_version bigint, payload jsonb, acl jsonb, causation_id uuid, facets jsonb, client_key text, traceparent text, correlation_id uuid, feed_seq bigint)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.consumer_events(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.consumer_done(p_consumer text, p_from bigint, p_to bigint) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.consumer_done(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.consumer_park(p_consumer text, p_from bigint, p_seq bigint, p_event uuid, p_reason text, p_error text, p_attempts bigint) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.consumer_park(NULL, $1, $2, $3, $4, $5, $6, $7); END $$;

CREATE FUNCTION wrapt_api_v1.consumer_block(p_consumer text, p_from bigint, p_to bigint, p_reason text, p_error text) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.consumer_block(NULL, $1, $2, $3, $4, $5); END $$;

CREATE FUNCTION wrapt_api_v1.consumer_resume(p_consumer text, p_from bigint, p_blocking bigint) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.consumer_resume(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.consumer_gap(p_consumer text, p_from bigint, p_through bigint, p_entry jsonb) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.consumer_gap(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.consumer_parked(p_consumer text, p_reason text, p_id uuid) RETURNS TABLE (id uuid, event_id uuid, feed_seq bigint)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.consumer_parked(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.consumer_retried(p_id uuid, p_reason text, p_error text, p_attempts bigint) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.consumer_retried(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.search_queue(p_module text, p_records uuid[], p_event text DEFAULT NULL, p_itself boolean DEFAULT true) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.search_queue(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.job_enqueue(p_job jsonb, p_run_at timestamptz, p_now timestamptz) RETURNS TABLE (id uuid, created boolean)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.job_enqueue(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.job_next_due(p_queue text, p_kinds text[]) RETURNS timestamptz
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.job_next_due(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.job_claim(p_queue text, p_kinds text[], p_limit bigint, p_worker text, p_until timestamptz, p_now timestamptz) RETURNS TABLE (id uuid, queue text, kind text, args jsonb, attempt bigint, max_attempts bigint, actor jsonb, correlation_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.job_claim(NULL, $1, $2, $3, $4, $5, $6); END $$;

CREATE FUNCTION wrapt_api_v1.job_heartbeat(p_id uuid, p_worker text, p_attempt bigint, p_until timestamptz, p_now timestamptz) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.job_heartbeat(NULL, $1, $2, $3, $4, $5); END $$;

CREATE FUNCTION wrapt_api_v1.job_progress(p_id uuid, p_worker text, p_attempt bigint, p_progress jsonb, p_now timestamptz) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.job_progress(NULL, $1, $2, $3, $4, $5); END $$;

CREATE FUNCTION wrapt_api_v1.job_finish(p_id uuid, p_worker text, p_attempt bigint, p_state text, p_next_attempt bigint, p_run_at timestamptz, p_finished boolean, p_errors jsonb, p_now timestamptz) RETURNS TABLE (state text, workflow_run_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.job_finish(NULL, $1, $2, $3, $4, $5, $6, $7, $8, $9); END $$;

CREATE FUNCTION wrapt_api_v1.job_cancel(p_id uuid, p_now timestamptz) RETURNS TABLE (state text, workflow_run_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.job_cancel(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.job_cancel_mine(p_now timestamptz) RETURNS TABLE (cancelled bigint, running bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.job_cancel_mine(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.plugin_job_kinds() RETURNS text[]
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.plugin_job_kinds(NULL); END $$;

CREATE FUNCTION wrapt_api_v1.singleton_acquire(p_names text[], p_holder text, p_until timestamptz, p_now timestamptz) RETURNS TABLE (name text, epoch bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.singleton_acquire(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.singleton_heartbeat(p_holder text, p_names text[], p_epochs bigint[], p_until timestamptz, p_now timestamptz) RETURNS TABLE (name text, epoch bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.singleton_heartbeat(NULL, $1, $2, $3, $4, $5); END $$;

CREATE FUNCTION wrapt_api_v1.singleton_release(p_name text, p_holder text, p_epoch bigint, p_now timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.singleton_release(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_start(p_run jsonb, p_now timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.workflow_start(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_lock(p_run uuid) RETURNS TABLE (id uuid, kind text, version bigint, subject_ref text, state text, step text, seq bigint, data jsonb, waiting_for text, resume jsonb, deadline timestamptz, current_job_id uuid, actor jsonb, correlation_id uuid, error text, finished_at timestamptz, compensate jsonb)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.workflow_lock(NULL, $1); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_set(p_run uuid, p_patch jsonb, p_now timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.workflow_set(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_step(p_run uuid, p_seq bigint) RETURNS TABLE (state text, outcome jsonb, job_id uuid, applied_at timestamptz)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.workflow_step(NULL, $1, $2); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_step_add(p_run uuid, p_seq bigint, p_step jsonb, p_now timestamptz) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.workflow_step_add(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_step_applied(p_run uuid, p_seq bigint, p_now timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.workflow_step_applied(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_job_add(p_job jsonb, p_run_at timestamptz, p_now timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.workflow_job_add(NULL, $1, $2, $3); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_jobs_cancel(p_run uuid, p_job uuid, p_running boolean, p_now timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN PERFORM wrapt_foundation_v1.workflow_jobs_cancel(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_signal_add(p_id uuid, p_run uuid, p_name text, p_payload jsonb, p_actor jsonb, p_now timestamptz) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.workflow_signal_add(NULL, $1, $2, $3, $4, $5, $6); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_signal_take(p_run uuid, p_name text, p_seq bigint, p_now timestamptz) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN wrapt_foundation_v1.workflow_signal_take(NULL, $1, $2, $3, $4); END $$;

CREATE FUNCTION wrapt_api_v1.workflow_signal(p_run uuid, p_seq bigint) RETURNS TABLE (name text, payload jsonb, received_at timestamptz)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ BEGIN RETURN QUERY SELECT * FROM wrapt_foundation_v1.workflow_signal(NULL, $1, $2); END $$;

-- ---- What a plugin may read ------------------------------------------------------------------

-- Its records, with their titles.
CREATE VIEW wrapt_api_v1.my_entity WITH (security_barrier) AS
SELECT e.id, e.prefix, e.number, e.external_key, e.parent_id, e.child_kind, e.child_number,
    e.module, e.entity_type, e.title, e.chip_state, e.state, e.merged_into, e.visibility,
    e.acl_principals, e.data_class, e.data_classes, e.project_id, e.shared_project_ids, e.openers,
    e.created_at, e.updated_at
FROM graph.entity e
WHERE (SELECT wrapt_api_v1.my_rights('prefix')) IS NULL
    OR e.prefix = ANY ((SELECT wrapt_api_v1.my_rights('prefix'))::text[])
    OR (e.prefix IS NULL AND e.module = ANY ((SELECT wrapt_api_v1.my_rights('module'))::text[]));

-- The links that touch its records, from either end. The other end is an id: `source_resolve` says
-- what it is.
CREATE VIEW wrapt_api_v1.my_link WITH (security_barrier) AS
SELECT l.id, l.from_id, l.to_id, l.kind, l.source, l.anchor, l.anchor_key, l.created_by,
    l.created_via, l.created_at
FROM graph.link l
WHERE (SELECT wrapt_api_v1.my_rights('prefix')) IS NULL
    OR EXISTS (SELECT 1 FROM wrapt_api_v1.my_entity e WHERE e.id = l.from_id)
    OR EXISTS (SELECT 1 FROM wrapt_api_v1.my_entity e WHERE e.id = l.to_id);

-- Its jobs.
CREATE VIEW wrapt_api_v1.my_job WITH (security_barrier) AS
SELECT j.id, j.queue, j.kind, j.args, j.state, j.priority, j.attempt, j.max_attempts, j.run_at,
    j.unique_key, j.ordering_key, j.schedule_name, j.progress, j.cancel_requested, j.actor,
    j.correlation_id, j.errors, j.workflow_run_id, j.step, j.created_at, j.updated_at, j.finished_at
FROM jobs.job j
WHERE (SELECT wrapt_api_v1.my_rights('job')) IS NULL
    OR j.kind = ANY ((SELECT wrapt_api_v1.my_rights('job'))::text[]);

-- What happened to its records, also the lines the server wrote.
CREATE VIEW wrapt_api_v1.my_activity WITH (security_barrier) AS
SELECT a.id, a.event_id, a.occurred_at, a.subject_id, a.subject_ref, a.actor, a.actor_user_id,
    a.kind, a.data, a.summary, a.notable, a.visibility, a.acl_principals, a.data_class
FROM events.activity a
WHERE (SELECT wrapt_api_v1.my_rights('prefix')) IS NULL
    OR EXISTS (SELECT 1 FROM wrapt_api_v1.my_entity e WHERE e.id = a.subject_id);

-- ---- Rights ----------------------------------------------------------------------------------

-- A migration that adds a function repeats these for it; a test finds one that everybody may call.
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA wrapt_foundation_v1, wrapt_api_v1 FROM PUBLIC;
GRANT USAGE ON SCHEMA wrapt_api_v1 TO wrapt_api_user;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA wrapt_api_v1 TO wrapt_api_user;
REVOKE INSERT, UPDATE, DELETE ON wrapt_api_v1.my_entity, wrapt_api_v1.my_link, wrapt_api_v1.my_job, wrapt_api_v1.my_activity FROM harness_wrapt_api_v1;
GRANT SELECT ON wrapt_api_v1.my_entity, wrapt_api_v1.my_link, wrapt_api_v1.my_job, wrapt_api_v1.my_activity TO wrapt_api_user;

GRANT USAGE ON SCHEMA wrapt_foundation_v1 TO wrapt_foundation;
GRANT EXECUTE ON FUNCTION
    wrapt_foundation_v1.session_owner, wrapt_foundation_v1.next_id,
    wrapt_foundation_v1.guard_shared, wrapt_foundation_v1.fence_set,
    wrapt_foundation_v1.fence_clear, wrapt_foundation_v1.event_publish,
    wrapt_foundation_v1.event_drop_unpublished, wrapt_foundation_v1.audit_append,
    wrapt_foundation_v1.activity_last, wrapt_foundation_v1.activity_add,
    wrapt_foundation_v1.source_find, wrapt_foundation_v1.source_resolve,
    wrapt_foundation_v1.key_next, wrapt_foundation_v1.entity_add,
    wrapt_foundation_v1.entity_set, wrapt_foundation_v1.entity_project_set,
    wrapt_foundation_v1.entity_share_set, wrapt_foundation_v1.entity_openers_set,
    wrapt_foundation_v1.entity_hold, wrapt_foundation_v1.entity_state,
    wrapt_foundation_v1.alias_add, wrapt_foundation_v1.link_add,
    wrapt_foundation_v1.link_remove, wrapt_foundation_v1.link_remove_between,
    wrapt_foundation_v1.link_fk_set, wrapt_foundation_v1.mention_set,
    wrapt_foundation_v1.user_mention_set, wrapt_foundation_v1.entity_merge,
    wrapt_foundation_v1.entity_unmerge, wrapt_foundation_v1.consumer_open,
    wrapt_foundation_v1.consumer_batch, wrapt_foundation_v1.consumer_events,
    wrapt_foundation_v1.consumer_done, wrapt_foundation_v1.consumer_park,
    wrapt_foundation_v1.consumer_block, wrapt_foundation_v1.consumer_resume,
    wrapt_foundation_v1.consumer_gap, wrapt_foundation_v1.consumer_parked,
    wrapt_foundation_v1.consumer_retried, wrapt_foundation_v1.search_queue,
    wrapt_foundation_v1.job_enqueue, wrapt_foundation_v1.job_next_due,
    wrapt_foundation_v1.job_claim, wrapt_foundation_v1.job_heartbeat,
    wrapt_foundation_v1.job_progress, wrapt_foundation_v1.job_finish,
    wrapt_foundation_v1.job_cancel, wrapt_foundation_v1.job_cancel_mine,
    wrapt_foundation_v1.plugin_job_kinds, wrapt_foundation_v1.singleton_acquire,
    wrapt_foundation_v1.singleton_heartbeat, wrapt_foundation_v1.singleton_release,
    wrapt_foundation_v1.workflow_start, wrapt_foundation_v1.workflow_lock,
    wrapt_foundation_v1.workflow_set, wrapt_foundation_v1.workflow_step,
    wrapt_foundation_v1.workflow_step_add, wrapt_foundation_v1.workflow_step_applied,
    wrapt_foundation_v1.workflow_job_add, wrapt_foundation_v1.workflow_jobs_cancel,
    wrapt_foundation_v1.workflow_signal_add, wrapt_foundation_v1.workflow_signal_take,
    wrapt_foundation_v1.workflow_signal
    TO wrapt_foundation;
