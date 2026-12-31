-- Consumers of events, the search queue, jobs, leader locks and workflows for plugins.
--
-- The program of a plugin runs its own consumers and workers. These functions give it the events
-- it may read and the jobs of its own kinds, and nothing else of `events.*` and `jobs.*`. The
-- server's own workers and consumers use them too. Times are given by the caller, who has one
-- clock for all of its statements.
--
-- Names a plugin gives (consumers, leader locks) start with a module of its own.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE FUNCTION wrapt_foundation_v1._own_name(p_owner text, p_name text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF wrapt_foundation_v1._may(p_owner, 'module', split_part(p_name, '.', 1)) IS NOT TRUE THEN
        PERFORM wrapt_foundation_v1._refuse('use the name of another module');
    END IF;
END
$$;

-- ---- consumers -------------------------------------------------------------------------------

-- Whether the plugin may read events of this type: its own, or approved.
CREATE FUNCTION wrapt_foundation_v1._may_read(p_owner text, p_type text) RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT wrapt_foundation_v1._may(p_owner, 'module', split_part(p_type, '.', 1))
        OR wrapt_foundation_v1._may(p_owner, 'event', p_type)
$$;

-- Whether an event it may read is meant for it: people mentioned belong to the owner of the record.
CREATE FUNCTION wrapt_foundation_v1._may_see(p_owner text, p_type text, p_subject uuid)
RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT p_type <> 'graph.user.mentioned'
        OR wrapt_foundation_v1._describes(p_owner, p_type, p_subject)
$$;

-- Makes the cursor of a consumer when it has none: from now on, or from the first event.
CREATE FUNCTION wrapt_foundation_v1.consumer_open(p_owner text, p_consumer text, p_from_now boolean)
RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_name(wrapt_foundation_v1._enter_program(p_owner), p_consumer);
    INSERT INTO events.consumer (name, last_feed_seq)
    VALUES (p_consumer, CASE WHEN p_from_now
        THEN COALESCE((SELECT max(o.feed_seq) FROM events.outbox o), 0) ELSE 0 END)
    ON CONFLICT (name) DO NOTHING;
END
$$;

-- What a consumer has before it, in one statement: its cursor and state, the head of the feed, the
-- positions of the next `p_limit` events it wants, how many events there are up to the last of
-- them, and the range that expired before it could read it. `p_types` or `p_modules` say what it
-- wants; both NULL is everything, which only the server may ask for. `blocking` is the position of
-- the event a blocked consumer stopped at. No row: it has no cursor yet.
CREATE FUNCTION wrapt_foundation_v1.consumer_batch(
    p_owner text, p_consumer text, p_types text[], p_modules text[], p_limit bigint
) RETURNS TABLE (last_feed_seq bigint, state text, blocked_reason text, head bigint, seqs bigint[],
    scanned bigint, blocking bigint, gap_from bigint, gap_through bigint, gap_reported boolean)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter_program(p_owner);
BEGIN
    PERFORM wrapt_foundation_v1._own_name(v_owner, p_consumer);
    IF NOT wrapt_foundation_v1._trusted(v_owner) AND (
        (p_types IS NULL AND p_modules IS NULL)
        OR EXISTS (SELECT 1 FROM unnest(p_types) t WHERE wrapt_foundation_v1._may_read(v_owner, t) IS NOT TRUE)
        OR EXISTS (SELECT 1 FROM unnest(p_modules) m WHERE wrapt_foundation_v1._may(v_owner, 'module', m) IS NOT TRUE)) THEN
        PERFORM wrapt_foundation_v1._refuse('read these events');
    END IF;
    RETURN QUERY
        WITH c AS (
            SELECT x.last_feed_seq AS pos, x.state AS st, x.blocked_reason AS why
            FROM events.consumer x WHERE x.name = p_consumer
        ), h AS (
            SELECT COALESCE(max(o.feed_seq), 0) AS top FROM events.outbox o
        ), m AS (
            SELECT COALESCE(array_agg(q.feed_seq ORDER BY q.feed_seq), '{}') AS list FROM (
                SELECT o.feed_seq FROM events.outbox o, c
                WHERE o.feed_seq > c.pos
                    AND (p_types IS NULL OR o.type = ANY (p_types))
                    AND (p_modules IS NULL OR split_part(o.type, '.', 1) = ANY (p_modules))
                    AND wrapt_foundation_v1._may_see(v_owner, o.type, o.subject_id)
                ORDER BY o.feed_seq LIMIT p_limit) q
        )
        SELECT c.pos, c.st, c.why, h.top, m.list,
            (SELECT count(*) FROM events.outbox o WHERE o.feed_seq > c.pos AND o.feed_seq <=
                CASE WHEN cardinality(m.list) >= p_limit THEN m.list[cardinality(m.list)] ELSE h.top END),
            CASE WHEN c.st = 'blocked' THEN
                (SELECT min(o.feed_seq) FROM events.outbox o WHERE o.feed_seq > c.pos) END,
            g.from_feed_seq, g.through_feed_seq, g.reported_at IS NOT NULL
        FROM c CROSS JOIN h CROSS JOIN m
            LEFT JOIN events.consumer_gap g ON g.consumer = p_consumer;
END
$$;

-- The events at these positions, in order. A type the plugin may not read is left out.
CREATE FUNCTION wrapt_foundation_v1.consumer_events(p_owner text, p_seqs bigint[])
RETURNS TABLE (id uuid, occurred_at timestamptz, event_type text, schema_version smallint,
    actor jsonb, subject_ref text, subject_id uuid, subject_version bigint, payload jsonb,
    acl jsonb, causation_id uuid, facets jsonb, client_key text, traceparent text,
    correlation_id uuid, feed_seq bigint)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter_program(p_owner);
BEGIN
    RETURN QUERY
        SELECT o.id, o.occurred_at, o.type, o.schema_version, o.actor, o.subject_ref, o.subject_id,
            o.subject_version, o.payload, o.acl, o.causation_id, o.facets, o.client_key,
            o.traceparent, o.correlation_id, o.feed_seq
        FROM events.outbox o
        WHERE o.feed_seq = ANY (p_seqs)
            AND (wrapt_foundation_v1._trusted(v_owner) OR (wrapt_foundation_v1._may_read(v_owner, o.type)
                AND wrapt_foundation_v1._may_see(v_owner, o.type, o.subject_id)))
        ORDER BY o.feed_seq;
END
$$;

-- Moves the cursor when it is still where the caller saw it. False: somebody else moved it.
CREATE FUNCTION wrapt_foundation_v1.consumer_done(p_owner text, p_consumer text, p_from bigint, p_to bigint)
RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_name(wrapt_foundation_v1._enter_program(p_owner), p_consumer);
    UPDATE events.consumer c SET last_feed_seq = p_to, updated_at = now()
    WHERE c.name = p_consumer AND c.last_feed_seq = p_from AND c.state = 'active';
    RETURN FOUND;
END
$$;

-- Moves the cursor over an event that failed and sets the event aside. `p_reason`: 'failed' or
-- 'unsupported'. False: somebody else moved the cursor.
CREATE FUNCTION wrapt_foundation_v1.consumer_park(
    p_owner text, p_consumer text, p_from bigint, p_seq bigint, p_event uuid, p_reason text,
    p_error text, p_attempts bigint
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT wrapt_foundation_v1.consumer_done(p_owner, p_consumer, p_from, p_seq) THEN
        RETURN false;
    END IF;
    INSERT INTO events.dead_letter (id, consumer, event_id, feed_seq, reason, error, attempts)
    VALUES (wrapt_foundation_v1.next_id(), p_consumer, p_event, p_seq, p_reason, p_error, p_attempts)
    ON CONFLICT (consumer, event_id) DO UPDATE SET feed_seq = EXCLUDED.feed_seq,
        reason = EXCLUDED.reason, error = EXCLUDED.error, attempts = EXCLUDED.attempts,
        parked_at = now(), resolved_at = NULL;
    RETURN true;
END
$$;

-- Stops the consumer at `p_to`, just before an event that failed.
CREATE FUNCTION wrapt_foundation_v1.consumer_block(
    p_owner text, p_consumer text, p_from bigint, p_to bigint, p_reason text, p_error text
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_name(wrapt_foundation_v1._enter_program(p_owner), p_consumer);
    UPDATE events.consumer c SET state = 'blocked', blocked_reason = p_reason, last_error = p_error,
        last_feed_seq = p_to, updated_at = now()
    WHERE c.name = p_consumer AND c.last_feed_seq = p_from AND c.state = 'active';
    RETURN FOUND;
END
$$;

-- Lets a blocked consumer go on, because its program now knows the event it stopped at. Not when
-- that event expired meanwhile: then an administrator decides.
CREATE FUNCTION wrapt_foundation_v1.consumer_resume(
    p_owner text, p_consumer text, p_from bigint, p_blocking bigint
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_name(wrapt_foundation_v1._enter_program(p_owner), p_consumer);
    UPDATE events.consumer c SET state = 'active', blocked_reason = NULL, last_error = NULL,
        updated_at = now()
    WHERE c.name = p_consumer AND c.state = 'blocked' AND c.last_feed_seq = p_from
        AND NOT EXISTS (SELECT 1 FROM events.consumer_gap g WHERE g.consumer = p_consumer)
        AND EXISTS (SELECT 1 FROM events.outbox o WHERE o.feed_seq = p_blocking);
    RETURN FOUND;
END
$$;

-- Notes that the consumer has seen that events expired before it could read them, and writes it
-- into the audit trail: `p_entry` says who, as for `audit_append`. True only the first time.
CREATE FUNCTION wrapt_foundation_v1.consumer_gap(
    p_owner text, p_consumer text, p_from bigint, p_through bigint, p_entry jsonb
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_name(wrapt_foundation_v1._enter_program(p_owner), p_consumer);
    UPDATE events.consumer_gap g SET reported_at = now()
    WHERE g.consumer = p_consumer AND g.reported_at IS NULL AND g.from_feed_seq = p_from
        AND g.through_feed_seq = p_through;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    PERFORM wrapt_foundation_v1._audit(p_entry || jsonb_build_object('category', 'security',
        'action', 'events.consumer.gap', 'outcome', 'success', 'subject_ref', NULL, 'subject_id', NULL,
        'details', jsonb_build_object('consumer', p_consumer, 'from_feed_seq', p_from,
            'through_feed_seq', p_through)));
    RETURN true;
END
$$;

-- The events a consumer has set aside, oldest first; `p_reason` NULL is any, and `p_id` picks one.
CREATE FUNCTION wrapt_foundation_v1.consumer_parked(p_owner text, p_consumer text, p_reason text, p_id uuid)
RETURNS TABLE (id uuid, event_id uuid, feed_seq bigint)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_name(wrapt_foundation_v1._enter_program(p_owner), p_consumer);
    RETURN QUERY SELECT d.id, d.event_id, d.feed_seq FROM events.dead_letter d
        WHERE d.consumer = p_consumer AND d.resolved_at IS NULL AND (p_reason IS NULL OR d.reason = p_reason)
            AND (p_id IS NULL OR d.id = p_id)
        ORDER BY d.feed_seq;
END
$$;

-- What came of trying an event again that was set aside: `p_error` NULL when it worked. False: it
-- was settled meanwhile.
CREATE FUNCTION wrapt_foundation_v1.consumer_retried(
    p_owner text, p_id uuid, p_reason text, p_error text, p_attempts bigint
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter_program(p_owner);
    v_consumer text;
BEGIN
    SELECT d.consumer INTO v_consumer FROM events.dead_letter d
    WHERE d.id = p_id AND d.resolved_at IS NULL FOR UPDATE;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    PERFORM wrapt_foundation_v1._own_name(v_owner, v_consumer);
    UPDATE events.dead_letter d SET
        resolved_at = CASE WHEN p_error IS NULL THEN now() END,
        reason = CASE WHEN p_error IS NULL THEN d.reason ELSE p_reason END,
        error = COALESCE(p_error, d.error),
        attempts = CASE WHEN p_error IS NULL THEN d.attempts ELSE p_attempts END
    WHERE d.id = p_id;
    RETURN true;
END
$$;

-- ---- search ----------------------------------------------------------------------------------

-- Has the search index read these records again, after this transaction commits. A record that
-- waits already waits once. `p_module` is the module that has the documents. With `p_event`,
-- Wrapt also asks the module which other records an event of this type touched, and indexes those.
-- The server names records of others with `p_itself` false: then only what they touched is indexed.
CREATE FUNCTION wrapt_foundation_v1.search_queue(
    p_owner text, p_module text, p_records uuid[], p_event text DEFAULT NULL,
    p_itself boolean DEFAULT true
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
BEGIN
    IF NOT wrapt_foundation_v1._trusted(v_owner) AND (
        wrapt_foundation_v1._may(v_owner, 'module', p_module) IS NOT TRUE
        OR EXISTS (SELECT 1 FROM unnest(p_records) r WHERE NOT EXISTS (
            SELECT 1 FROM graph.entity e WHERE e.id = r
                AND wrapt_foundation_v1._owns(v_owner, e.prefix, e.module)))) THEN
        PERFORM wrapt_foundation_v1._refuse('have records of another module indexed');
    END IF;
    INSERT INTO search.queue AS q (module, entity_id, itself, events, turn, queued_at, due_at)
    SELECT p_module, r.id, p_itself, array_remove(ARRAY[p_event], NULL), gen_random_uuid(),
        clock_timestamp(), clock_timestamp()
    FROM (SELECT DISTINCT x AS id FROM unnest(p_records) x WHERE x IS NOT NULL ORDER BY 1) r
    ON CONFLICT (module, entity_id) DO UPDATE SET itself = q.itself OR EXCLUDED.itself,
        events = CASE WHEN q.events @> EXCLUDED.events THEN q.events ELSE q.events || EXCLUDED.events END,
        turn = EXCLUDED.turn, due_at = EXCLUDED.due_at, attempts = 0, last_error = NULL;
END
$$;

-- ---- jobs ------------------------------------------------------------------------------------

-- Refuses kinds that are not the plugin's own. Every worker names its kinds; only the server may
-- ask for all (NULL).
CREATE FUNCTION wrapt_foundation_v1._own_kinds(p_owner text, p_kinds text[]) RETURNS void
LANGUAGE plpgsql STABLE AS $$
BEGIN
    IF NOT wrapt_foundation_v1._trusted(p_owner) AND (p_kinds IS NULL OR EXISTS (
        SELECT 1 FROM unnest(p_kinds) k WHERE wrapt_foundation_v1._may(p_owner, 'job', k) IS NOT TRUE)) THEN
        PERFORM wrapt_foundation_v1._refuse('use the jobs of another module');
    END IF;
END
$$;

-- The next place behind an ordering key. Its lock is a statement of its own, so the read after it
-- sees every enqueuer that held it before; only READ COMMITTED takes a new snapshot for it.
CREATE FUNCTION wrapt_foundation_v1._ordering_next(p_key text) RETURNS bigint
LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        PERFORM wrapt_foundation_v1._fail('WP422',
            'a job with an ordering key must be enqueued in a READ COMMITTED transaction');
    END IF;
    PERFORM pg_advisory_xact_lock(1245839362, hashtext(p_key));
    RETURN COALESCE((SELECT max(j.ordering_seq) FROM jobs.job j WHERE j.ordering_key = p_key), 0) + 1;
END
$$;

-- Queues a job: {"id", "queue", "kind", "args", "priority", "max_attempts", "unique_key",
-- "ordering_key", "schedule_name", "actor", "correlation_id"}. While a job with the same unique key
-- waits or runs, there is no second one: `created` is false and `id` is the one that is there.
-- The keys of a plugin are its own: another plugin's equal key does not meet them.
-- No row: the other job ended in this moment, try again.
CREATE FUNCTION wrapt_foundation_v1.job_enqueue(
    p_owner text, p_job jsonb, p_run_at timestamptz, p_now timestamptz
) RETURNS TABLE (id uuid, created boolean)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_seq bigint;
    d record;
BEGIN
    SELECT * INTO d FROM jsonb_to_record(p_job) AS x(id uuid, queue text, kind text, args jsonb,
        priority smallint, max_attempts bigint, unique_key text, ordering_key text,
        schedule_name text, actor jsonb, correlation_id uuid);
    IF NOT wrapt_foundation_v1._trusted(v_owner) THEN
        PERFORM wrapt_foundation_v1._own_kinds(v_owner, ARRAY[d.kind]);
        IF wrapt_foundation_v1._may(v_owner, 'queue', d.queue) IS NOT TRUE THEN
            PERFORM wrapt_foundation_v1._refuse('use this queue');
        END IF;
        d.unique_key := v_owner || ':' || d.unique_key;
        d.ordering_key := v_owner || ':' || d.ordering_key;
        d.schedule_name := NULL;
    END IF;
    IF d.ordering_key IS NOT NULL THEN
        v_seq := wrapt_foundation_v1._ordering_next(d.ordering_key);
    END IF;
    FOR v_try IN 1..CASE WHEN d.unique_key IS NULL THEN 1 ELSE 3 END LOOP
        INSERT INTO jobs.job AS j (id, queue, kind, args, state, priority, attempt, max_attempts, run_at,
            unique_key, ordering_key, ordering_seq, schedule_name, actor, correlation_id, created_at, updated_at)
        VALUES (d.id, d.queue, d.kind, d.args, 'available', d.priority, 0, d.max_attempts, p_run_at,
            d.unique_key, d.ordering_key, v_seq, d.schedule_name, d.actor, d.correlation_id, p_now, p_now)
        ON CONFLICT (unique_key) WHERE unique_key IS NOT NULL AND state IN ('available', 'retryable', 'running')
            DO NOTHING
        RETURNING j.id INTO id;
        IF FOUND THEN
            created := true;
            RETURN NEXT;
            RETURN;
        END IF;
        SELECT j.id INTO id FROM jobs.job j
        WHERE j.unique_key = d.unique_key AND j.state IN ('available', 'retryable', 'running');
        IF FOUND THEN
            created := false;
            RETURN NEXT;
            RETURN;
        END IF;
    END LOOP;
END
$$;

-- When the next job of these kinds is due in a queue; NULL when there is none or the queue is
-- paused.
CREATE FUNCTION wrapt_foundation_v1.job_next_due(p_owner text, p_queue text, p_kinds text[])
RETURNS timestamptz
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_kinds(wrapt_foundation_v1._enter_program(p_owner), p_kinds);
    RETURN CASE WHEN EXISTS (SELECT 1 FROM jobs.queue q WHERE q.name = p_queue AND NOT q.paused) THEN (
        SELECT min(t.at) FROM (
            SELECT (SELECT j.run_at FROM jobs.job j
                WHERE j.queue = p_queue AND j.state IN ('available', 'retryable') AND j.priority = p
                    AND NOT j.cancel_requested AND (p_kinds IS NULL OR j.kind = ANY (p_kinds))
                ORDER BY j.run_at LIMIT 1) AS at
            FROM generate_series(0, 4) p) t) END;
END
$$;

-- Takes up to `p_limit` jobs of these kinds that are due, for the worker `p_worker` until
-- `p_until`. One claim at a time in a queue, so its limit holds for the whole cluster and for all
-- programs together. Jobs with an ordering key start one after the other. A claim that meets
-- another one for the same key from another queue fails with the unique index
-- `job_ordering_running_idx`: try again.
CREATE FUNCTION wrapt_foundation_v1.job_claim(
    p_owner text, p_queue text, p_kinds text[], p_limit bigint, p_worker text, p_until timestamptz,
    p_now timestamptz
) RETURNS TABLE (id uuid, queue text, kind text, args jsonb, attempt bigint, max_attempts bigint,
    actor jsonb, correlation_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_kinds(wrapt_foundation_v1._enter_program(p_owner), p_kinds);
    -- A statement of its own: the claim below sees what the claimer before it has committed.
    PERFORM pg_advisory_xact_lock(1245839361, hashtext(p_queue));
    RETURN QUERY
        WITH free AS (
            SELECT greatest(q.max_concurrency - (SELECT count(*) FROM jobs.job r
                WHERE r.queue = q.name AND r.state = 'running'), 0) AS n
            FROM jobs.queue q WHERE q.name = p_queue AND NOT q.paused
        ), next AS (
            SELECT j.id FROM jobs.job j
            WHERE j.queue = p_queue AND j.state IN ('available', 'retryable') AND j.run_at <= p_now
                AND NOT j.cancel_requested AND (p_kinds IS NULL OR j.kind = ANY (p_kinds))
                AND (j.ordering_key IS NULL OR NOT EXISTS (
                    SELECT 1 FROM jobs.job o WHERE o.ordering_key = j.ordering_key AND o.id <> j.id
                        AND (o.state = 'running' OR (o.state IN ('available', 'retryable')
                            AND o.ordering_seq < j.ordering_seq))))
            ORDER BY j.priority, j.run_at, j.id
            LIMIT least(p_limit, COALESCE((SELECT f.n FROM free f), 0))
            FOR UPDATE SKIP LOCKED
        )
        UPDATE jobs.job j SET state = 'running', attempt = j.attempt + 1, lease_until = p_until,
            worker_id = p_worker, updated_at = p_now
        FROM next WHERE j.id = next.id
        RETURNING j.id, j.queue, j.kind, j.args, j.attempt, j.max_attempts, j.actor, j.correlation_id;
END
$$;

-- Keeps a job that runs. Returns whether somebody asked to cancel it; NULL: the job is not this
-- worker's any more.
CREATE FUNCTION wrapt_foundation_v1.job_heartbeat(
    p_owner text, p_id uuid, p_worker text, p_attempt bigint, p_until timestamptz, p_now timestamptz
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter_program(p_owner);
    v_cancel boolean;
BEGIN
    UPDATE jobs.job j SET lease_until = p_until, updated_at = p_now
    WHERE j.id = p_id AND j.worker_id = p_worker AND j.attempt = p_attempt AND j.state = 'running'
        AND wrapt_foundation_v1._may(v_owner, 'job', j.kind)
    RETURNING j.cancel_requested INTO v_cancel;
    RETURN v_cancel;
END
$$;

-- Notes how far a job is. False: the job is not this worker's any more.
CREATE FUNCTION wrapt_foundation_v1.job_progress(
    p_owner text, p_id uuid, p_worker text, p_attempt bigint, p_progress jsonb, p_now timestamptz
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter_program(p_owner);
BEGIN
    UPDATE jobs.job j SET progress = p_progress, updated_at = p_now
    WHERE j.id = p_id AND j.worker_id = p_worker AND j.attempt = p_attempt AND j.state = 'running'
        AND wrapt_foundation_v1._may(v_owner, 'job', j.kind);
    RETURN FOUND;
END
$$;

-- Ends an attempt: `p_state` with the count `p_next_attempt`, run again at `p_run_at` (NULL keeps
-- it), `p_finished` when it is over, `p_errors` a list to add (the last ten stay). A job that
-- would run again although it was asked to stop is cancelled. No row: the job is not this
-- worker's any more, and nothing changed.
CREATE FUNCTION wrapt_foundation_v1.job_finish(
    p_owner text, p_id uuid, p_worker text, p_attempt bigint, p_state text, p_next_attempt bigint,
    p_run_at timestamptz, p_finished boolean, p_errors jsonb, p_now timestamptz
) RETURNS TABLE (state text, workflow_run_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter_program(p_owner);
    v_again boolean := p_state IN ('retryable', 'available');
BEGIN
    RETURN QUERY UPDATE jobs.job j SET
        state = CASE WHEN j.cancel_requested AND v_again THEN 'cancelled' ELSE p_state END,
        attempt = CASE WHEN j.cancel_requested AND v_again THEN p_attempt ELSE p_next_attempt END,
        run_at = COALESCE(p_run_at, j.run_at),
        lease_until = NULL,
        worker_id = NULL,
        finished_at = CASE WHEN p_finished OR (j.cancel_requested AND v_again) THEN p_now END,
        updated_at = p_now,
        errors = COALESCE((SELECT jsonb_agg(s.e ORDER BY s.i) FROM (
            SELECT a.e, a.i FROM jsonb_array_elements(j.errors || p_errors) WITH ORDINALITY AS a(e, i)
            ORDER BY a.i DESC LIMIT 10) s), '[]')
    WHERE j.id = p_id AND j.worker_id IS NOT DISTINCT FROM p_worker AND j.attempt = p_attempt
        AND j.state = 'running' AND wrapt_foundation_v1._may(v_owner, 'job', j.kind)
    RETURNING j.state, j.workflow_run_id;
END
$$;

-- Cancels one job. A job that waits is cancelled at once, one that runs is asked to stop. Returns
-- the state it had, and its workflow, which the caller then ends.
CREATE FUNCTION wrapt_foundation_v1.job_cancel(p_owner text, p_id uuid, p_now timestamptz)
RETURNS TABLE (state text, workflow_run_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_kind text;
BEGIN
    SELECT j.kind, j.state, j.workflow_run_id INTO v_kind, state, workflow_run_id
    FROM jobs.job j WHERE j.id = p_id FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    PERFORM wrapt_foundation_v1._own_kinds(v_owner, ARRAY[v_kind]);
    UPDATE jobs.job j SET updated_at = p_now, cancel_requested = j.cancel_requested OR j.state = 'running',
        state = CASE WHEN j.state = 'running' THEN j.state ELSE 'cancelled' END,
        finished_at = CASE WHEN j.state = 'running' THEN j.finished_at ELSE p_now END
    WHERE j.id = p_id AND j.state IN ('available', 'retryable', 'running');
    RETURN NEXT;
END
$$;

-- For the purge of a plugin: cancels all its jobs that wait and ends its workflows. Returns how
-- many went and how many still run.
CREATE FUNCTION wrapt_foundation_v1.job_cancel_mine(p_owner text, p_now timestamptz)
RETURNS TABLE (cancelled bigint, running bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_kinds text[] := wrapt_foundation_v1._rights(v_owner, 'job');
BEGIN
    IF wrapt_foundation_v1._trusted(v_owner) THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'the server has no jobs of its own to purge');
    END IF;
    UPDATE jobs.workflow_run r SET state = 'cancelled', error = 'purged', finished_at = p_now,
        updated_at = p_now, current_job_id = NULL, waiting_for = NULL, timeout_step = NULL,
        wake_at = NULL, resume = NULL
    WHERE r.kind = ANY (v_kinds) AND r.finished_at IS NULL;
    WITH waiting AS (
        SELECT j.id FROM jobs.job j WHERE j.kind = ANY (v_kinds) AND j.state IN ('available', 'retryable')
        ORDER BY j.id FOR UPDATE
    )
    UPDATE jobs.job j SET state = 'cancelled', finished_at = p_now, updated_at = p_now
    FROM waiting w WHERE j.id = w.id;
    GET DIAGNOSTICS cancelled = ROW_COUNT;
    SELECT count(*) INTO running FROM jobs.job j WHERE j.kind = ANY (v_kinds) AND j.state = 'running';
    RETURN NEXT;
END
$$;

-- The job kinds of all installed plugins: the server's scheduler fires their schedules too.
CREATE FUNCTION wrapt_foundation_v1.plugin_job_kinds(p_owner text) RETURNS text[]
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT wrapt_foundation_v1._trusted(wrapt_foundation_v1._enter(p_owner)) THEN
        PERFORM wrapt_foundation_v1._refuse('list the jobs of all plugins');
    END IF;
    RETURN (SELECT COALESCE(array_agg(r.value ORDER BY r.value), '{}')
        FROM wrapt_foundation_v1.plugin_right r WHERE r.kind = 'job');
END
$$;

-- ---- leader locks ----------------------------------------------------------------------------

-- `events.consumer.<name>` is the lock of a consumer: the name of the consumer decides.
CREATE FUNCTION wrapt_foundation_v1._own_singletons(p_owner text, p_names text[]) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter_program(p_owner);
    v_name text;
BEGIN
    IF NOT wrapt_foundation_v1._trusted(v_owner) THEN
        FOREACH v_name IN ARRAY p_names LOOP
            PERFORM wrapt_foundation_v1._own_name(v_owner, regexp_replace(v_name, '^events\.consumer\.', ''));
        END LOOP;
    END IF;
END
$$;

-- Takes the locks nobody holds at `p_now`. `epoch` grows with every holder.
CREATE FUNCTION wrapt_foundation_v1.singleton_acquire(
    p_owner text, p_names text[], p_holder text, p_until timestamptz, p_now timestamptz
) RETURNS TABLE (name text, epoch bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_singletons(p_owner, p_names);
    RETURN QUERY
        INSERT INTO jobs.singleton AS s (name, holder, epoch, lease_until, acquired_at, heartbeat_at)
        SELECT w.n, p_holder, 1, p_until, p_now, p_now FROM unnest(p_names) AS w(n)
        WHERE NOT EXISTS (SELECT 1 FROM jobs.singleton h WHERE h.name = w.n AND h.lease_until >= p_now)
        ORDER BY w.n
        ON CONFLICT ON CONSTRAINT singleton_pkey DO UPDATE SET holder = p_holder, epoch = s.epoch + 1,
            lease_until = p_until, acquired_at = p_now, heartbeat_at = p_now
        WHERE s.lease_until < p_now
        RETURNING s.name, s.epoch;
END
$$;

-- Keeps locks; returns the ones the caller still holds.
CREATE FUNCTION wrapt_foundation_v1.singleton_heartbeat(
    p_owner text, p_holder text, p_names text[], p_epochs bigint[], p_until timestamptz, p_now timestamptz
) RETURNS TABLE (name text, epoch bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_singletons(p_owner, p_names);
    RETURN QUERY
        UPDATE jobs.singleton s SET lease_until = p_until, heartbeat_at = p_now
        FROM unnest(p_names, p_epochs) AS h(name, epoch)
        WHERE s.name = h.name AND s.epoch = h.epoch AND s.holder = p_holder
        RETURNING s.name, s.epoch;
END
$$;

-- Gives a lock back at once.
CREATE FUNCTION wrapt_foundation_v1.singleton_release(
    p_owner text, p_name text, p_holder text, p_epoch bigint, p_now timestamptz
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_singletons(p_owner, ARRAY[p_name]);
    UPDATE jobs.singleton s SET lease_until = p_now
    WHERE s.name = p_name AND s.holder = p_holder AND s.epoch = p_epoch;
END
$$;

-- ---- workflows -------------------------------------------------------------------------------
-- The rules of a workflow are in `wrapt-jobs`, which a plugin has too. Here are its steps in the
-- tables, for the plugin's own runs. A signal and a deadline are jobs of the server's own kinds
-- `jobs.workflow_signal` and `jobs.workflow_deadline`: its worker moves the run on.

-- Refuses a run whose kind is not the plugin's own. Returns whether there is one.
CREATE FUNCTION wrapt_foundation_v1._own_run(p_owner text, p_run uuid) RETURNS boolean
LANGUAGE plpgsql AS $$
DECLARE
    v_kind text;
BEGIN
    SELECT r.kind INTO v_kind FROM jobs.workflow_run r WHERE r.id = p_run;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    PERFORM wrapt_foundation_v1._own_kinds(p_owner, ARRAY[v_kind]);
    RETURN true;
END
$$;

-- Starts a run: {"id", "kind", "version", "subject_ref", "step", "data", "deadline", "job_id",
-- "actor", "correlation_id", "compensate"}. `workflow_job_add` adds the job `job_id`.
CREATE FUNCTION wrapt_foundation_v1.workflow_start(p_owner text, p_run jsonb, p_now timestamptz)
RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_kinds(wrapt_foundation_v1._enter(p_owner), ARRAY[p_run->>'kind']);
    INSERT INTO jobs.workflow_run (id, kind, version, subject_ref, state, step, seq, data, deadline,
        current_job_id, actor, correlation_id, started_at, updated_at, compensate)
    SELECT d.id, d.kind, d.version, d.subject_ref, 'running', d.step, 1, p_run->'data', d.deadline, d.job_id,
        d.actor, d.correlation_id, p_now, p_now, NULLIF(d.compensate, 'null')
    FROM jsonb_to_record(p_run) AS d(id uuid, kind text, version bigint, subject_ref text, step text,
        deadline timestamptz, job_id uuid, actor jsonb, correlation_id uuid, compensate jsonb);
END
$$;

-- Locks a run and returns it.
CREATE FUNCTION wrapt_foundation_v1.workflow_lock(p_owner text, p_run uuid)
RETURNS TABLE (id uuid, kind text, version bigint, subject_ref text, state text, step text, seq bigint,
    data jsonb, waiting_for text, resume jsonb, deadline timestamptz, current_job_id uuid, actor jsonb,
    correlation_id uuid, error text, finished_at timestamptz, compensate jsonb)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT wrapt_foundation_v1._own_run(wrapt_foundation_v1._enter(p_owner), p_run) THEN
        RETURN;
    END IF;
    RETURN QUERY SELECT r.id, r.kind, r.version, r.subject_ref, r.state, r.step, r.seq, r.data,
        r.waiting_for, r.resume, r.deadline, r.current_job_id, r.actor, r.correlation_id, r.error,
        r.finished_at, r.compensate
        FROM jobs.workflow_run r WHERE r.id = p_run FOR UPDATE;
END
$$;

-- Changes a run: the fields given of {"state", "step", "seq", "data", "error", "current_job_id"},
-- and "finished": true to end it. What it waited for ("waiting_for", "timeout_step", "wake_at",
-- "resume") is always replaced: left out, it waits for nothing.
CREATE FUNCTION wrapt_foundation_v1.workflow_set(p_owner text, p_run uuid, p_patch jsonb, p_now timestamptz)
RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_run(wrapt_foundation_v1._enter(p_owner), p_run);
    UPDATE jobs.workflow_run r SET
        state = COALESCE(p_patch->>'state', r.state),
        step = COALESCE(p_patch->>'step', r.step),
        seq = COALESCE((p_patch->>'seq')::bigint, r.seq),
        data = CASE WHEN p_patch ? 'data' THEN p_patch->'data' ELSE r.data END,
        error = CASE WHEN p_patch ? 'error' THEN p_patch->>'error' ELSE r.error END,
        current_job_id = CASE WHEN p_patch ? 'current_job_id'
            THEN (p_patch->>'current_job_id')::uuid ELSE r.current_job_id END,
        finished_at = CASE WHEN p_patch->'finished' = 'true' THEN p_now ELSE r.finished_at END,
        waiting_for = p_patch->>'waiting_for',
        timeout_step = p_patch->>'timeout_step',
        wake_at = (p_patch->>'wake_at')::timestamptz,
        resume = NULLIF(p_patch->'resume', 'null'),
        updated_at = p_now
    WHERE r.id = p_run;
END
$$;

-- What is recorded for one step of a run.
CREATE FUNCTION wrapt_foundation_v1.workflow_step(p_owner text, p_run uuid, p_seq bigint)
RETURNS TABLE (state text, outcome jsonb, job_id uuid, applied_at timestamptz)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_run(wrapt_foundation_v1._enter(p_owner), p_run);
    RETURN QUERY SELECT s.state, s.outcome, s.job_id, s.applied_at FROM jobs.workflow_step s
        WHERE s.run_id = p_run AND s.seq = p_seq;
END
$$;

-- Records how a step ended: {"step", "attempt", "state", "outcome", "error", "job_id",
-- "started_at"}. A step ends once: false when it is recorded already. The last statement of the
-- step's own transaction, so its writes and its record are saved together or not at all.
CREATE FUNCTION wrapt_foundation_v1.workflow_step_add(
    p_owner text, p_run uuid, p_seq bigint, p_step jsonb, p_now timestamptz
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_run(wrapt_foundation_v1._enter(p_owner), p_run);
    INSERT INTO jobs.workflow_step (run_id, seq, step, attempt, state, outcome, error, job_id,
        started_at, finished_at)
    SELECT p_run, p_seq, d.step, d.attempt, d.state, d.outcome, d.error, d.job_id,
        COALESCE(d.started_at, p_now), p_now
    FROM jsonb_to_record(p_step) AS d(step text, attempt bigint, state text, outcome jsonb, error text,
        job_id uuid, started_at timestamptz)
    ON CONFLICT (run_id, seq) DO NOTHING;
    RETURN FOUND;
END
$$;

-- Notes that the outcome of a step has been carried out.
CREATE FUNCTION wrapt_foundation_v1.workflow_step_applied(p_owner text, p_run uuid, p_seq bigint, p_now timestamptz)
RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_run(wrapt_foundation_v1._enter(p_owner), p_run);
    UPDATE jobs.workflow_step s SET applied_at = p_now WHERE s.run_id = p_run AND s.seq = p_seq;
END
$$;

-- Queues a job of a run: {"id", "kind", "queue", "priority", "max_attempts", "run_id", "step",
-- "args", "actor", "correlation_id"}. `args` names the run in "run_id", and so does the field, which
-- a signal leaves out. `kind` is a kind of the plugin or one of the two of the server.
CREATE FUNCTION wrapt_foundation_v1.workflow_job_add(
    p_owner text, p_job jsonb, p_run_at timestamptz, p_now timestamptz
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_kind text := p_job->>'kind';
BEGIN
    IF NOT wrapt_foundation_v1._trusted(v_owner) THEN
        -- Whoever runs the job goes by the run in its arguments.
        IF NOT wrapt_foundation_v1._own_run(v_owner, (p_job->'args'->>'run_id')::uuid)
            OR (p_job->>'run_id')::uuid <> (p_job->'args'->>'run_id')::uuid THEN
            PERFORM wrapt_foundation_v1._refuse('queue a job for this workflow');
        END IF;
        IF v_kind NOT IN ('jobs.workflow_signal', 'jobs.workflow_deadline') THEN
            PERFORM wrapt_foundation_v1._own_kinds(v_owner, ARRAY[v_kind]);
            IF wrapt_foundation_v1._may(v_owner, 'queue', p_job->>'queue') IS NOT TRUE THEN
                PERFORM wrapt_foundation_v1._refuse('use this queue');
            END IF;
        END IF;
    END IF;
    INSERT INTO jobs.job (id, queue, kind, args, state, priority, attempt, max_attempts, run_at,
        workflow_run_id, step, actor, correlation_id, created_at, updated_at)
    SELECT d.id, d.queue, d.kind, d.args, 'available', d.priority, 0, d.max_attempts, p_run_at,
        d.run_id, d.step, d.actor, d.correlation_id, p_now, p_now
    FROM jsonb_to_record(p_job) AS d(id uuid, queue text, kind text, args jsonb, priority smallint,
        max_attempts bigint, run_id uuid, step text, actor jsonb, correlation_id uuid);
END
$$;

-- Cancels jobs of a run that wait: all of them, or the one given. With `p_running`, those that run
-- are asked to stop.
CREATE FUNCTION wrapt_foundation_v1.workflow_jobs_cancel(
    p_owner text, p_run uuid, p_job uuid, p_running boolean, p_now timestamptz
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_run(wrapt_foundation_v1._enter(p_owner), p_run);
    UPDATE jobs.job j SET state = 'cancelled', finished_at = p_now, updated_at = p_now
    WHERE j.workflow_run_id = p_run AND (p_job IS NULL OR j.id = p_job)
        AND j.state IN ('available', 'retryable');
    IF p_running THEN
        UPDATE jobs.job j SET cancel_requested = true, updated_at = p_now
        WHERE j.workflow_run_id = p_run AND (p_job IS NULL OR j.id = p_job) AND j.state = 'running';
    END IF;
END
$$;

-- Keeps a signal for a run until a step takes it. False: there is no such run.
CREATE FUNCTION wrapt_foundation_v1.workflow_signal_add(
    p_owner text, p_id uuid, p_run uuid, p_name text, p_payload jsonb, p_actor jsonb, p_now timestamptz
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT wrapt_foundation_v1._own_run(wrapt_foundation_v1._enter(p_owner), p_run) THEN
        RETURN false;
    END IF;
    INSERT INTO jobs.workflow_signal (id, run_id, name, payload, actor, received_at)
    VALUES (p_id, p_run, p_name, p_payload, p_actor, p_now);
    RETURN true;
EXCEPTION WHEN foreign_key_violation THEN
    -- The run was purged in this moment. The caller's transaction goes on.
    RETURN false;
END
$$;

-- Takes the oldest waiting signal of this name for the step `p_seq`. False: there is none.
CREATE FUNCTION wrapt_foundation_v1.workflow_signal_take(
    p_owner text, p_run uuid, p_name text, p_seq bigint, p_now timestamptz
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_id uuid;
BEGIN
    PERFORM wrapt_foundation_v1._own_run(wrapt_foundation_v1._enter(p_owner), p_run);
    SELECT s.id INTO v_id FROM jobs.workflow_signal s
    WHERE s.run_id = p_run AND s.name = p_name AND s.consumed_at IS NULL
    ORDER BY s.received_at, s.id LIMIT 1 FOR UPDATE;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    UPDATE jobs.workflow_signal s SET consumed_at = p_now, consumed_seq = p_seq WHERE s.id = v_id;
    RETURN true;
END
$$;

-- The signal a step has taken.
CREATE FUNCTION wrapt_foundation_v1.workflow_signal(p_owner text, p_run uuid, p_seq bigint)
RETURNS TABLE (name text, payload jsonb, received_at timestamptz)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1._own_run(wrapt_foundation_v1._enter(p_owner), p_run);
    RETURN QUERY SELECT s.name, s.payload, s.received_at FROM jobs.workflow_signal s
        WHERE s.run_id = p_run AND s.consumed_seq = p_seq ORDER BY s.received_at, s.id LIMIT 1;
END
$$;
