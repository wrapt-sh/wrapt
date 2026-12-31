-- Which plugins reach the database with a login of their own, and what each of them may use.
--
-- A plugin that runs as a program of its own has no right on the shared tables (graph, events,
-- audit, jobs). It calls `wrapt_api_v1`. Those functions do their work here, in
-- `wrapt_foundation_v1`: every function takes the plugin it acts for first. NULL means the plugin
-- that is logged in. A foundation, a plugin whose functions run inside the transactions of other
-- plugins, gives its own id.
--
-- Names that start with `_` are internal. Every function that is called from outside is
-- SECURITY DEFINER with a fixed search_path and no right for PUBLIC.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE wrapt_foundation_v1.plugin (
    id text PRIMARY KEY CHECK (id ~ '^[a-z][a-z0-9-]*$'),
    -- The database login of a plugin that runs as its own program. A foundation that is compiled
    -- into the server has none.
    login text UNIQUE,
    foundation boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- What a plugin owns, and what it may use of others:
--   module     a name it owns: its records without a key, and events `<module>.…`
--   prefix     a key prefix it owns
--   namespace  a namespace of external keys it owns
--   link_kind  a shared link kind it may use
--   event      an event type of others it may read
--   job        a job kind it owns
--   queue      a queue its jobs may wait in
CREATE TABLE wrapt_foundation_v1.plugin_right (
    plugin_id text NOT NULL REFERENCES wrapt_foundation_v1.plugin (id),
    kind text NOT NULL CHECK (kind IN
        ('module', 'prefix', 'namespace', 'link_kind', 'event', 'job', 'queue')),
    value text NOT NULL,
    PRIMARY KEY (plugin_id, kind, value)
);
-- One owner for each name.
CREATE UNIQUE INDEX plugin_right_owner_idx ON wrapt_foundation_v1.plugin_right (kind, value)
    WHERE kind IN ('module', 'prefix', 'namespace', 'job');

-- "No new files: a purge of this module has begun."
CREATE TABLE wrapt_foundation_v1.fence (
    module text PRIMARY KEY,
    set_at timestamptz NOT NULL
);

-- The Directory while it is compiled into the server: its functions run for the CRM and others.
INSERT INTO wrapt_foundation_v1.plugin (id, foundation) VALUES ('directory', true);
INSERT INTO wrapt_foundation_v1.plugin_right (plugin_id, kind, value) VALUES
    ('directory', 'module', 'directory'),
    ('directory', 'prefix', 'C'),
    ('directory', 'prefix', 'P');

-- ---- who is calling --------------------------------------------------------------------------

-- The plugin that is logged in. `@core` is the server itself: its own code checks what each of
-- its modules may do. `@module` is a compiled-in module on a login of its own
-- ([db.plugin_pools]): it may do here what its role may still do directly.
CREATE FUNCTION wrapt_foundation_v1.session_owner() RETURNS text
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_plugin text;
    v_role text := current_setting('role');
BEGIN
    SELECT p.id INTO v_plugin FROM wrapt_foundation_v1.plugin p WHERE p.login = session_user;
    IF FOUND THEN
        RETURN v_plugin;
    END IF;
    IF pg_has_role(session_user, 'harness_app', 'MEMBER')
        OR pg_has_role(session_user, 'harness_migrator', 'MEMBER') THEN
        RETURN '@core';
    END IF;
    IF starts_with(session_user::text, 'workplace_plugin_') AND v_role <> 'none'
        AND has_table_privilege(v_role, 'graph.link', 'INSERT') THEN
        RETURN '@module';
    END IF;
    RAISE EXCEPTION 'this login belongs to no installed plugin'
        USING ERRCODE = 'insufficient_privilege';
END
$$;

-- The plugin a call acts for.
CREATE FUNCTION wrapt_foundation_v1._enter(p_owner text) RETURNS text
LANGUAGE plpgsql STABLE AS $$
DECLARE
    v_session text := wrapt_foundation_v1.session_owner();
BEGIN
    IF p_owner IS NULL OR p_owner = v_session THEN
        RETURN v_session;
    END IF;
    IF EXISTS (SELECT 1 FROM wrapt_foundation_v1.plugin p WHERE p.id = p_owner AND p.foundation) THEN
        RETURN p_owner;
    END IF;
    RAISE EXCEPTION '% may not act for %', v_session, p_owner
        USING ERRCODE = 'insufficient_privilege';
END
$$;

-- `_enter` for the work of a program: workers and consumers. A compiled-in module has none of
-- its own, the server does it for all of them.
CREATE FUNCTION wrapt_foundation_v1._enter_program(p_owner text) RETURNS text
LANGUAGE plpgsql STABLE AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
BEGIN
    IF v_owner = '@module' THEN
        PERFORM wrapt_foundation_v1._refuse('run jobs or consumers');
    END IF;
    RETURN v_owner;
END
$$;

-- Whether the server's own checks stand in front of the call.
CREATE FUNCTION wrapt_foundation_v1._trusted(p_owner text) RETURNS boolean
LANGUAGE sql IMMUTABLE AS $$ SELECT starts_with(p_owner, '@') $$;

CREATE FUNCTION wrapt_foundation_v1._refuse(p_what text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'this plugin may not %', p_what USING ERRCODE = 'insufficient_privilege';
END
$$;

-- The other failures: 'WP404' there is no such row, 'WP409' its state does not allow it,
-- 'WP422' the value is wrong. No message carries a title or another value of a row.
CREATE FUNCTION wrapt_foundation_v1._fail(p_code text, p_what text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '%', p_what USING ERRCODE = p_code;
END
$$;

-- ---- what it may do --------------------------------------------------------------------------

CREATE FUNCTION wrapt_foundation_v1._may(p_owner text, p_kind text, p_value text) RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT wrapt_foundation_v1._trusted(p_owner) OR EXISTS (
        SELECT 1 FROM wrapt_foundation_v1.plugin_right r
        WHERE r.plugin_id = p_owner AND r.kind = p_kind AND r.value = p_value)
$$;

-- All values of one kind of right.
CREATE FUNCTION wrapt_foundation_v1._rights(p_owner text, p_kind text) RETURNS text[]
LANGUAGE sql STABLE AS $$
    SELECT COALESCE(array_agg(r.value), '{}') FROM wrapt_foundation_v1.plugin_right r
    WHERE r.plugin_id = p_owner AND r.kind = p_kind
$$;

-- Whether a record belongs to the plugin: by its key prefix, or by its module when it has none.
CREATE FUNCTION wrapt_foundation_v1._owns(p_owner text, p_prefix text, p_module text)
RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN p_prefix IS NULL THEN wrapt_foundation_v1._may(p_owner, 'module', p_module)
        ELSE wrapt_foundation_v1._may(p_owner, 'prefix', p_prefix) END
$$;

-- ---- ids -------------------------------------------------------------------------------------

-- A UUIDv7 that is greater than every one this transaction made before: the events of one
-- transaction are published in the order of their ids. The microseconds go into `rand_a`.
CREATE FUNCTION wrapt_foundation_v1.next_id() RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_now bigint := (extract(epoch FROM clock_timestamp()) * 1000000)::bigint;
    v_last bigint := NULLIF(current_setting('wrapt.last_id', true), '')::bigint;
BEGIN
    IF v_last IS NOT NULL AND v_now <= v_last THEN
        v_now := v_last + 1;
    END IF;
    PERFORM set_config('wrapt.last_id', v_now::text, true);
    RETURN (lpad(to_hex(v_now / 1000), 12, '0') || '7' || lpad(to_hex((v_now % 1000) * 4), 3, '0')
        || substr(replace(gen_random_uuid()::text, '-', ''), 17))::uuid;
END
$$;

-- ---- the guard of files ----------------------------------------------------------------------

-- Two levels of transaction locks, always the module first, then the record. An upload takes both
-- shared, deleting a record takes the record exclusive, a purge takes the module exclusive.
CREATE FUNCTION wrapt_foundation_v1._guard_key(p_module text, p_record uuid) RETURNS bigint
LANGUAGE sql IMMUTABLE AS $$
    SELECT hashtextextended('wrapt.guard:' || p_module || COALESCE(':' || p_record::text, ''), 0)
$$;

-- Holds the module, and the record when one is given, until the transaction ends. Returns whether
-- the module still takes files: false once a purge has set the fence.
CREATE FUNCTION wrapt_foundation_v1.guard_shared(p_owner text, p_module text, p_record uuid)
RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT wrapt_foundation_v1._may(wrapt_foundation_v1._enter(p_owner), 'module', p_module) THEN
        PERFORM wrapt_foundation_v1._refuse('guard another module');
    END IF;
    PERFORM pg_advisory_xact_lock_shared(wrapt_foundation_v1._guard_key(p_module, NULL));
    IF p_record IS NOT NULL THEN
        PERFORM pg_advisory_xact_lock_shared(wrapt_foundation_v1._guard_key(p_module, p_record));
    END IF;
    -- A statement of its own sees what was committed while this one waited for the lock.
    RETURN NOT EXISTS (SELECT 1 FROM wrapt_foundation_v1.fence f WHERE f.module = p_module);
END
$$;

-- With a record: nobody uploads to it any more until this transaction ends. Without one: nobody
-- uploads to the module.
CREATE FUNCTION wrapt_foundation_v1.guard_exclusive(p_owner text, p_module text, p_record uuid)
RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT wrapt_foundation_v1._may(wrapt_foundation_v1._enter(p_owner), 'module', p_module) THEN
        PERFORM wrapt_foundation_v1._refuse('guard another module');
    END IF;
    IF p_record IS NULL THEN
        PERFORM pg_advisory_xact_lock(wrapt_foundation_v1._guard_key(p_module, NULL));
    ELSE
        PERFORM pg_advisory_xact_lock_shared(wrapt_foundation_v1._guard_key(p_module, NULL));
        PERFORM pg_advisory_xact_lock(wrapt_foundation_v1._guard_key(p_module, p_record));
    END IF;
END
$$;

-- "No new files", from the commit of this transaction on. It waits for the uploads that run.
CREATE FUNCTION wrapt_foundation_v1.fence_set(p_owner text, p_module text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM wrapt_foundation_v1.guard_exclusive(p_owner, p_module, NULL);
    -- The clock, not the start of the transaction: it may have waited long for the lock.
    INSERT INTO wrapt_foundation_v1.fence AS f (module, set_at) VALUES (p_module, clock_timestamp())
    ON CONFLICT (module) DO UPDATE SET set_at = EXCLUDED.set_at;
END
$$;

-- Takes the fence away when it was set before `p_before`: the plugin is installed again. Only
-- Wrapt decides that. A purge that began meanwhile keeps its fence.
CREATE FUNCTION wrapt_foundation_v1.fence_clear(p_owner text, p_module text, p_before timestamptz)
RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT wrapt_foundation_v1._trusted(wrapt_foundation_v1._enter(p_owner)) THEN
        PERFORM wrapt_foundation_v1._refuse('take a fence away');
    END IF;
    DELETE FROM wrapt_foundation_v1.fence f WHERE f.module = p_module AND f.set_at < p_before;
    RETURN FOUND;
END
$$;
