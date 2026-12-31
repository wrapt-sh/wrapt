-- The Directory's write functions for other plugins, part 1: what they need of the platform.
--
-- `directory_api_v1` holds the write rules of the Directory, so that a plugin that runs as a
-- program of its own can write into the Directory inside its own transaction. The next migrations
-- have the rules and the functions a plugin calls. This one has only what the rules write outside
-- the Directory's tables: events and the graph, through the platform's functions with the
-- Directory as the owner (`wrapt_foundation_v1`), and the old CRM rows.
--
-- `migrators.toml` declares the schema (`api`). A name that starts with `_` is internal. Every
-- function that a plugin calls is SECURITY DEFINER with a fixed search_path; the internal ones run
-- inside those.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Who writes in this call: the plugin, the person or program it acts for, and what the caller
-- has: `emit` when its events are wired, `graph` when it has the graph.
CREATE TYPE directory_api_v1.writer AS (
    source text,
    actor_id uuid,
    actor jsonb,
    correlation uuid,
    emit boolean,
    graph boolean
);

-- What an event is about: a reference, and who may see it (the `acl` of an event).
CREATE TYPE directory_api_v1.about AS (
    id uuid,
    reference text,
    version bigint,
    acl jsonb
);

-- A failure that ends the transaction. The detail is a code, never a value from a row.
CREATE FUNCTION directory_api_v1._fail(p_code text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'directory: %', p_code USING ERRCODE = 'WD001', DETAIL = p_code;
END
$$;

-- The plugin that calls. A plugin that is logged in writes only in its own name, whatever it says.
-- The server's own login serves every plugin that still runs inside it, so it says which one.
CREATE FUNCTION directory_api_v1._caller(p_named text) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    v_plugin text := wrapt_foundation_v1.session_owner();
BEGIN
    IF v_plugin = '@module' THEN
        v_plugin := translate(substr(session_user, length('workplace_plugin_') + 1), '_', '-');
    END IF;
    -- The Directory keeps its records for every plugin: it takes out what a removed one said.
    IF v_plugin IN ('@core', 'directory') AND p_named IS NOT NULL THEN
        RETURN p_named;
    END IF;
    IF v_plugin = '@core' OR p_named <> v_plugin THEN
        RAISE EXCEPTION 'directory: a plugin writes only in its own name'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN v_plugin;
END
$$;

-- Whether the server or the Directory itself calls: its own code has compared the call with the
-- plugin's manifest and with what the plugin may see. A plugin with a login of its own is asked for
-- nothing but its login: what it says about itself in a call does not count.
CREATE FUNCTION directory_api_v1._from_server() RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT wrapt_foundation_v1.session_owner() IN ('@core', '@module', 'directory')
$$;

-- ---- who may see an event ------------------------------------------------------------------

-- Data classes in their canonical order, each once.
CREATE FUNCTION directory_api_v1._classes(p_names text[]) RETURNS text[]
LANGUAGE sql IMMUTABLE AS $$
    SELECT COALESCE(array_agg(c.name ORDER BY c.rank, c.name COLLATE "C"), '{}') FROM (
        SELECT DISTINCT n AS name, COALESCE(array_position(
            ARRAY['revenue', 'crm.pii', 'recordings.private', 'analytics.pii', 'secrets'], n), 6) AS rank
        FROM unnest(p_names) n WHERE n IS NOT NULL
    ) c
$$;

-- A JSON list as a text array.
CREATE FUNCTION directory_api_v1._texts(p_list jsonb) RETURNS text[]
LANGUAGE sql IMMUTABLE AS $$
    SELECT COALESCE(array_agg(t.v ORDER BY t.o), '{}')
    FROM jsonb_array_elements_text(COALESCE(p_list, '[]')) WITH ORDINALITY AS t(v, o)
$$;

-- The classes an event asks for.
CREATE FUNCTION directory_api_v1._acl_classes(p_acl jsonb) RETURNS text[]
LANGUAGE sql IMMUTABLE AS $$
    SELECT directory_api_v1._classes(
        ARRAY[p_acl->>'data_class'] || directory_api_v1._texts(p_acl->'data_classes'))
$$;

-- Sets the classes that count beside those of the contacts; left out when they are all of them.
CREATE FUNCTION directory_api_v1._acl_set_besides(p_acl jsonb, p_names text[]) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE WHEN directory_api_v1._classes(p_names) = directory_api_v1._acl_classes(p_acl)
        THEN p_acl - 'besides_contacts'
        ELSE p_acl || jsonb_build_object('besides_contacts', directory_api_v1._classes(p_names)) END
$$;

-- Who may see a row: its visibility, people, class and project.
CREATE FUNCTION directory_api_v1._acl(
    p_visibility text, p_principals uuid[], p_class text, p_project uuid
) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$
    SELECT jsonb_build_object('visibility', p_visibility, 'principals', to_jsonb(p_principals),
            'data_class', p_class)
        || CASE WHEN p_project IS NULL THEN '{}'::jsonb
                ELSE jsonb_build_object('project_id', p_project) END
$$;

-- Adds the term of the contact `p_id`, which `p_openers` open. `p_own` when the event is about
-- this contact, so the class of its row is asked for through the term and not beside it.
CREATE FUNCTION directory_api_v1._acl_about(
    p_acl jsonb, p_id uuid, p_openers text[], p_own boolean
) RETURNS jsonb
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    v_acl jsonb := p_acl;
    v_term jsonb;
BEGIN
    IF p_openers IS NULL THEN
        RETURN p_acl;
    END IF;
    IF p_own THEN
        v_acl := directory_api_v1._acl_set_besides(v_acl, '{}');
    END IF;
    v_term := jsonb_build_object('id', p_id, 'openers', to_jsonb(p_openers))
        || CASE WHEN v_acl->>'project_id' IS NULL THEN '{}'::jsonb
                ELSE jsonb_build_object('project', v_acl->'project_id') END;
    RETURN v_acl || jsonb_build_object('contacts', (
        SELECT jsonb_agg(t.v ORDER BY (t.v->>'id')::uuid) FROM (
            SELECT v FROM jsonb_array_elements(COALESCE(v_acl->'contacts', '[]')) v
            WHERE (v->>'id')::uuid <> p_id
            UNION ALL SELECT v_term
        ) t(v)));
END
$$;

-- ---- the graph -----------------------------------------------------------------------------

-- Who writes, as the platform's functions want it.
CREATE FUNCTION directory_api_v1._origin(p_who directory_api_v1.writer) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$
    SELECT jsonb_build_object('actor', p_who.actor, 'user_id', p_who.actor_id,
        'correlation_id', p_who.correlation)
$$;

-- Locks a record of the graph for a change and returns its state; NULL when the graph has none.
CREATE FUNCTION directory_api_v1._graph_lock(p_id uuid) RETURNS text
LANGUAGE sql AS $$
    SELECT r.state FROM wrapt_foundation_v1.source_resolve('directory', ARRAY[p_id], 'update') r
$$;

-- A title as the graph keeps it; NULL when it is empty or too long.
CREATE FUNCTION directory_api_v1._graph_title(p_title text) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE WHEN char_length(t.title) BETWEEN 1 AND 500 THEN t.title END FROM (SELECT btrim(p_title,
        U&'\0009\000A\000B\000C\000D\0020\0085\00A0\1680\2000\2001\2002\2003\2004\2005\2006\2007\2008\2009\200A\2028\2029\202F\205F\3000')
        AS title) t
$$;

-- Registers a person (`P`) or an organization (`C`) and returns the number of its key.
CREATE FUNCTION directory_api_v1._graph_register(
    p_id uuid, p_kind text, p_title text, p_chip_state text, p_project uuid, p_visibility text,
    p_principals uuid[], p_class text
) RETURNS bigint
LANGUAGE sql AS $$
    SELECT wrapt_foundation_v1.entity_add('directory', jsonb_build_object('id', p_id,
        'prefix', CASE p_kind WHEN 'person' THEN 'P' ELSE 'C' END, 'title', p_title,
        'chip_state', p_chip_state, 'project_id', p_project, 'visibility', p_visibility,
        'principals', to_jsonb(p_principals), 'data_class', p_class))
$$;

-- Changes the title of a record that is still there, or who may see it.
CREATE FUNCTION directory_api_v1._graph_set(
    p_who directory_api_v1.writer, p_id uuid, p_patch jsonb
) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF directory_api_v1._graph_lock(p_id) IN ('active', 'archived', 'deleted') THEN
        PERFORM wrapt_foundation_v1.entity_set('directory', ARRAY[p_id], p_patch,
            directory_api_v1._origin(p_who));
    END IF;
END
$$;

-- Moves a record to `p_to` when its state is one of `p_from`; another state, or no record, means
-- that another step did it already.
CREATE FUNCTION directory_api_v1._graph_set_state(
    p_who directory_api_v1.writer, p_id uuid, p_from text[], p_to text
) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF p_to = 'purged' THEN
        PERFORM wrapt_foundation_v1.entity_hold('directory', ARRAY[p_id], ARRAY[p_id]);
    END IF;
    IF directory_api_v1._graph_lock(p_id) = ANY(p_from) THEN
        PERFORM 1 FROM wrapt_foundation_v1.entity_state('directory', ARRAY[p_id], p_to,
            directory_api_v1._origin(p_who));
    END IF;
END
$$;

-- ---- the CRM's old rows --------------------------------------------------------------------

-- Deletes the old CRM rows the Directory wrote for people and organizations it is taking away.
-- TEMPORARY, as `legacy.rs`: they exist only while the CRM keeps its own tables beside the
-- Directory's. A CRM that is not in this database has none.
CREATE FUNCTION directory_api_v1._crm_delete_unadopted(p_ids uuid[]) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF to_regclass('crm.person') IS NULL THEN
        RETURN;
    END IF;
    DELETE FROM crm.person_email e USING crm.person p
    WHERE e.person_id = p.id AND p.id = ANY(p_ids) AND p.origin = 'directory';
    DELETE FROM crm.affiliation a USING crm.person p
    WHERE a.person_id = p.id AND p.id = ANY(p_ids) AND p.origin = 'directory';
    DELETE FROM crm.person WHERE id = ANY(p_ids) AND origin = 'directory';
    DELETE FROM crm.affiliation a USING crm.company c
    WHERE a.company_id = c.id AND c.id = ANY(p_ids) AND c.origin = 'directory' AND a.source = 'directory';
    DELETE FROM crm.company_domain d USING crm.company c
    WHERE d.company_id = c.id AND c.id = ANY(p_ids) AND c.origin = 'directory';
    DELETE FROM crm.company WHERE id = ANY(p_ids) AND origin = 'directory';
END
$$;

-- Deletes the old copy of an address the Directory holds no more, of a person the CRM has not
-- adopted.
CREATE FUNCTION directory_api_v1._crm_forget_email(p_project uuid, p_email text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF to_regclass('crm.person') IS NULL THEN
        RETURN;
    END IF;
    DELETE FROM crm.person_email e USING crm.person p
    WHERE e.person_id = p.id AND e.project_id = p_project AND e.email = p_email AND p.origin = 'directory'
      AND NOT EXISTS (SELECT 1 FROM directory.identifier i WHERE i.project_id = p_project
        AND i.kind = 'email' AND i.value_norm = p_email AND i.valid_to IS NULL);
END
$$;

-- Deletes the old copy of where a person the CRM has not adopted works.
CREATE FUNCTION directory_api_v1._crm_forget_affiliation(p_person uuid, p_organization uuid) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF to_regclass('crm.person') IS NULL THEN
        RETURN;
    END IF;
    DELETE FROM crm.affiliation a USING crm.person p
    WHERE a.person_id = p.id AND p.id = p_person AND a.company_id = p_organization
      AND p.origin = 'directory' AND a.source = 'directory';
END
$$;
