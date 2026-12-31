-- The Directory's write functions for other plugins, part 1: what they need of the platform.
--
-- `directory_api_v1` holds the write rules of the Directory, so that a plugin that runs as a
-- program of its own can write into the Directory inside its own transaction. The next migration
-- has the rules and the functions a plugin calls. This one has only what the rules write
-- outside the Directory's tables: events, the graph and the old CRM rows. The functions here take
-- the writer, they do not check a right of their own, and nobody but the functions of this schema
-- may call them. They are the place to change when the platform offers the same functions itself.
--
-- The schema itself is declared in `migrators.toml` (`api`). A name that starts with `_` is internal. Every function that a plugin may call is
-- SECURITY DEFINER with a fixed search_path; the internal ones run inside those.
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

-- The plugin that calls. The login of a plugin is its name, whatever the caller says. The
-- server's own login serves every plugin that still runs inside it, so it says which one.
CREATE FUNCTION directory_api_v1._caller(p_named text) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    v_plugin text;
BEGIN
    IF session_user LIKE 'workplace\_plugin\_%' THEN
        v_plugin := translate(substr(session_user, length('workplace_plugin_') + 1), '_', '-');
        -- The Directory keeps its records for every plugin: it takes out what a removed one said.
        IF v_plugin = 'directory' AND p_named IS NOT NULL THEN
            RETURN p_named;
        END IF;
        IF p_named IS NOT NULL AND p_named <> v_plugin THEN
            RAISE EXCEPTION 'directory: a plugin writes only in its own name'
                USING ERRCODE = 'insufficient_privilege';
        END IF;
        RETURN v_plugin;
    END IF;
    IF p_named IS NULL OR NOT pg_has_role(session_user, 'harness_directory', 'MEMBER') THEN
        RAISE EXCEPTION 'directory: the caller is no plugin'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN p_named;
END
$$;

-- A UUIDv7 that is greater than every one this transaction made before: the events of one
-- transaction are published in the order of their ids. The microseconds go to `rand_a`.
CREATE FUNCTION directory_api_v1._new_id() RETURNS uuid
LANGUAGE plpgsql AS $$
DECLARE
    v_now bigint := (extract(epoch FROM clock_timestamp()) * 1000000)::bigint;
    v_last bigint := NULLIF(current_setting('directory_api.last_id', true), '')::bigint;
BEGIN
    IF v_last IS NOT NULL AND v_now <= v_last THEN
        v_now := v_last + 1;
    END IF;
    PERFORM set_config('directory_api.last_id', v_now::text, true);
    RETURN (lpad(to_hex(v_now / 1000), 12, '0') || '7' || lpad(to_hex((v_now % 1000) * 4), 3, '0')
        || substr(replace(gen_random_uuid()::text, '-', ''), 17))::uuid;
END
$$;

-- A moment as the server writes it in JSON.
CREATE FUNCTION directory_api_v1._instant(p_at timestamptz) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
    SELECT rtrim(rtrim(to_char(p_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US'), '0'), '.') || 'Z'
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

-- Who may see two things at once.
CREATE FUNCTION directory_api_v1._acl_both(a jsonb, b jsonb) RETURNS jsonb
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    v_classes text[] := directory_api_v1._classes(
        directory_api_v1._acl_classes(a) || directory_api_v1._acl_classes(b));
    v_principals text[];
    v_projects uuid[];
    v_contacts jsonb;
    v_acl jsonb;
BEGIN
    SELECT COALESCE(array_agg(DISTINCT p ORDER BY p), '{}') INTO v_principals
    FROM unnest(directory_api_v1._texts(a->'principals')) p
    WHERE p = ANY(directory_api_v1._texts(b->'principals'));
    SELECT COALESCE(array_agg(DISTINCT p::uuid ORDER BY p::uuid), '{}') INTO v_projects
    FROM unnest(ARRAY[a->>'project_id', b->>'project_id']
        || directory_api_v1._texts(a->'also_projects')
        || directory_api_v1._texts(b->'also_projects')) p
    WHERE p IS NOT NULL;
    SELECT jsonb_agg(t.v ORDER BY (t.v->>'id')::uuid, (t.v->>'project')::uuid NULLS FIRST,
        t.v->'openers') INTO v_contacts
    FROM (SELECT v FROM jsonb_array_elements(COALESCE(a->'contacts', '[]')) v
          UNION SELECT v FROM jsonb_array_elements(COALESCE(b->'contacts', '[]')) v) t(v);
    v_acl := directory_api_v1._acl(
        CASE WHEN a->>'visibility' = 'org' AND b->>'visibility' = 'org' THEN 'org' ELSE 'restricted' END,
        '{}', v_classes[1], v_projects[1]);
    v_acl := v_acl || jsonb_build_object('principals', to_jsonb(v_principals));
    IF cardinality(v_classes) >= 2 THEN
        v_acl := v_acl || jsonb_build_object('data_classes', to_jsonb(v_classes));
    END IF;
    IF cardinality(v_projects) >= 2 THEN
        v_acl := v_acl || jsonb_build_object('also_projects', to_jsonb(v_projects[2:]));
    END IF;
    IF v_contacts IS NOT NULL THEN
        v_acl := v_acl || jsonb_build_object('contacts', v_contacts);
    END IF;
    RETURN directory_api_v1._acl_set_besides(v_acl,
        CASE WHEN a ? 'besides_contacts' THEN directory_api_v1._texts(a->'besides_contacts')
             ELSE directory_api_v1._acl_classes(a) END
        || CASE WHEN b ? 'besides_contacts' THEN directory_api_v1._texts(b->'besides_contacts')
                ELSE directory_api_v1._acl_classes(b) END);
END
$$;

-- ---- events --------------------------------------------------------------------------------

-- Writes one event of `p_module` in version 1 of its type.
CREATE FUNCTION directory_api_v1._event(
    p_who directory_api_v1.writer, p_module text, p_type text,
    p_about directory_api_v1.about, p_payload jsonb
) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF p_who.actor IS NULL OR p_who.correlation IS NULL THEN
        PERFORM directory_api_v1._fail('internal');
    END IF;
    INSERT INTO events.outbox (id, type, schema_version, module, actor, subject_ref, subject_id,
        subject_version, payload, acl, correlation_id)
    VALUES (directory_api_v1._new_id(), p_type, 1, p_module, p_who.actor, p_about.reference,
        p_about.id, p_about.version, p_payload, p_about.acl, p_who.correlation);
END
$$;

-- ---- the graph -----------------------------------------------------------------------------

-- An entity of the graph as an event names it.
CREATE FUNCTION directory_api_v1._graph_about(p_id uuid) RETURNS directory_api_v1.about
LANGUAGE plpgsql STABLE AS $$
DECLARE
    e graph.entity;
    v_parent bigint;
    v_classes text[];
    v_shared uuid[];
    v_about directory_api_v1.about;
BEGIN
    SELECT * INTO e FROM graph.entity WHERE id = p_id;
    IF NOT FOUND THEN
        PERFORM directory_api_v1._fail('not_found');
    END IF;
    SELECT number INTO v_parent FROM graph.entity WHERE id = e.parent_id;
    v_classes := directory_api_v1._classes(e.data_class || e.data_classes);
    v_about.id := p_id;
    v_about.reference := COALESCE(e.external_key, e.prefix || '-' || COALESCE(v_parent, e.number)
        || COALESCE('/' || e.child_kind || '-' || e.child_number, ''));
    v_about.acl := directory_api_v1._acl(e.visibility, e.acl_principals, v_classes[1], e.project_id);
    IF cardinality(v_classes) >= 2 THEN
        v_about.acl := v_about.acl || jsonb_build_object('data_classes', to_jsonb(v_classes));
    END IF;
    v_shared := ARRAY(SELECT DISTINCT p FROM unnest(e.shared_project_ids) p
        WHERE p IS DISTINCT FROM e.project_id ORDER BY p);
    IF cardinality(v_shared) > 0 THEN
        v_about.acl := v_about.acl || jsonb_build_object('shared_projects', to_jsonb(v_shared));
    END IF;
    v_about.acl := directory_api_v1._acl_about(v_about.acl, p_id, e.openers, true);
    RETURN v_about;
END
$$;

-- `graph.entity.acl_changed`, `graph.entity.purged`: an event about one entity.
CREATE FUNCTION directory_api_v1._graph_event(
    p_who directory_api_v1.writer, p_type text, p_id uuid
) RETURNS void
LANGUAGE sql AS $$
    SELECT directory_api_v1._event(p_who, 'graph', p_type, directory_api_v1._graph_about(p_id), '{}')
$$;

-- `graph.entity.merged` and `graph.entity.unmerged`.
CREATE FUNCTION directory_api_v1._graph_pair_event(
    p_who directory_api_v1.writer, p_type text, p_loser uuid, p_winner uuid
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    l directory_api_v1.about := directory_api_v1._graph_about(p_loser);
    w directory_api_v1.about := directory_api_v1._graph_about(p_winner);
    v_payload jsonb;
BEGIN
    v_payload := jsonb_build_object(
        'loser', jsonb_build_object('id', l.id, 'ref', l.reference),
        'winner', jsonb_build_object('id', w.id, 'ref', w.reference));
    l.acl := directory_api_v1._acl_both(l.acl, w.acl);
    PERFORM directory_api_v1._event(p_who, 'graph', p_type, l, v_payload);
END
$$;

-- `graph.link.created` or `graph.link.deleted` for each link of the list.
CREATE FUNCTION directory_api_v1._graph_link_events(
    p_who directory_api_v1.writer, p_type text, p_links jsonb
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_link jsonb;
    f directory_api_v1.about;
    t directory_api_v1.about;
    v_payload jsonb;
BEGIN
    FOR v_link IN SELECT v FROM jsonb_array_elements(p_links) v LOOP
        f := directory_api_v1._graph_about((v_link->>'from_id')::uuid);
        t := directory_api_v1._graph_about((v_link->>'to_id')::uuid);
        v_payload := jsonb_build_object('link_id', v_link->'id', 'kind', v_link->'kind',
            'source', v_link->'source',
            'from', jsonb_build_object('id', f.id, 'ref', f.reference),
            'to', jsonb_build_object('id', t.id, 'ref', t.reference));
        f.acl := directory_api_v1._acl_both(f.acl, t.acl);
        PERFORM directory_api_v1._event(p_who, 'graph', p_type, f, v_payload);
    END LOOP;
END
$$;

-- One link as the record of a merge keeps it.
CREATE FUNCTION directory_api_v1._graph_link_json(l graph.link) RETURNS jsonb
LANGUAGE sql STABLE AS $$
    SELECT jsonb_build_object('id', l.id, 'from_id', l.from_id, 'to_id', l.to_id, 'kind', l.kind,
        'source', l.source, 'anchor', l.anchor, 'anchor_key', l.anchor_key,
        'created_by', l.created_by, 'created_via', l.created_via,
        'created_at', directory_api_v1._instant(l.created_at))
$$;

-- Locks one entity of the Directory for a change and returns its state; NULL when the graph has
-- none. The Directory owns people and companies; the CRM did before it.
CREATE FUNCTION directory_api_v1._graph_lock(p_id uuid) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    v_state text;
    v_owned boolean;
BEGIN
    SELECT state, COALESCE(prefix IN ('P', 'C'), false) AND module IN ('directory', 'crm')
        INTO v_state, v_owned FROM graph.entity WHERE id = p_id FOR UPDATE;
    IF NOT v_owned THEN
        PERFORM directory_api_v1._fail('internal');
    END IF;
    RETURN v_state;
END
$$;

-- Locks the entities `p_ids` for a change of the links that point at `p_targets`: first the
-- entities whose text mentions one of them, as a sync of mentions does, each time in the order
-- of the ids.
CREATE FUNCTION directory_api_v1._graph_lock_after_mentions(p_ids uuid[], p_targets uuid[])
RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_locked uuid[] := '{}';
    v_fresh uuid[];
BEGIN
    FOR v_round IN 0..3 LOOP
        v_fresh := ARRAY(SELECT DISTINCT from_id FROM graph.link
            WHERE to_id = ANY(p_targets) AND source LIKE 'mention:%'
              AND NOT (from_id = ANY(p_ids)) AND NOT (from_id = ANY(v_locked)) ORDER BY from_id);
        EXIT WHEN v_round > 0 AND v_fresh = '{}';
        IF v_fresh <> '{}' THEN
            PERFORM 1 FROM graph.entity WHERE id = ANY(v_fresh) ORDER BY id FOR UPDATE;
            v_locked := v_locked || v_fresh;
        END IF;
        IF v_round = 0 THEN
            PERFORM 1 FROM graph.entity WHERE id = ANY(p_ids) ORDER BY id FOR UPDATE;
        END IF;
    END LOOP;
END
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
    p_who directory_api_v1.writer, p_id uuid, p_kind text, p_title text, p_chip_state text,
    p_project uuid, p_visibility text, p_principals uuid[], p_class text
) RETURNS bigint
LANGUAGE plpgsql AS $$
DECLARE
    v_number bigint;
BEGIN
    IF p_who.actor IS NULL THEN
        PERFORM directory_api_v1._fail('internal');
    END IF;
    v_number := CASE p_kind WHEN 'person' THEN nextval('graph.key_seq_p') ELSE nextval('graph.key_seq_c') END;
    INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility,
        acl_principals, data_class, data_classes, project_id)
    VALUES (p_id, CASE p_kind WHEN 'person' THEN 'P' ELSE 'C' END, v_number, 'directory',
        CASE p_kind WHEN 'person' THEN 'person' ELSE 'company' END, p_title, p_chip_state,
        p_visibility, ARRAY(SELECT DISTINCT p FROM unnest(p_principals) p ORDER BY p), p_class,
        CASE WHEN p_class IS NULL THEN '{}' ELSE ARRAY[p_class] END, p_project);
    RETURN v_number;
END
$$;

-- Writes who opens a contact to the graph's copy. A contact that hears it for the first time and
-- opens through the CRM alone follows the rule it followed before: no event.
CREATE FUNCTION directory_api_v1._graph_set_openers(
    p_who directory_api_v1.writer, p_id uuid, p_openers text[]
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_before text[];
    v_list text[] := ARRAY(SELECT DISTINCT o COLLATE "C" FROM unnest(p_openers) o ORDER BY 1);
BEGIN
    SELECT openers INTO v_before FROM graph.entity WHERE id = p_id
        AND state NOT IN ('merged', 'erased', 'purged') FOR NO KEY UPDATE;
    IF NOT FOUND OR v_before = v_list THEN
        RETURN;
    END IF;
    UPDATE graph.entity SET openers = v_list, updated_at = now() WHERE id = p_id;
    IF v_before IS NOT NULL OR EXISTS (SELECT 1 FROM unnest(v_list) o WHERE o NOT LIKE 'crm/%') THEN
        PERFORM directory_api_v1._graph_event(p_who, 'graph.entity.acl_changed', p_id);
    END IF;
END
$$;

-- Sets who may see an entity, without a data class.
CREATE FUNCTION directory_api_v1._graph_set_acl(
    p_who directory_api_v1.writer, p_id uuid, p_visibility text, p_principals uuid[]
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_state text := directory_api_v1._graph_lock(p_id);
    v_principals uuid[] := ARRAY(SELECT DISTINCT p FROM unnest(p_principals) p ORDER BY p);
BEGIN
    IF v_state IS NULL OR v_state IN ('merged', 'erased', 'purged') THEN
        RETURN;
    END IF;
    UPDATE graph.entity SET visibility = p_visibility, acl_principals = v_principals,
        data_class = NULL, data_classes = '{}', updated_at = now()
    WHERE id = p_id AND (visibility <> p_visibility OR data_class IS NOT NULL OR data_classes <> '{}'
        OR ARRAY(SELECT DISTINCT p FROM unnest(acl_principals) p ORDER BY p) <> v_principals);
    IF FOUND THEN
        PERFORM directory_api_v1._graph_event(p_who, 'graph.entity.acl_changed', p_id);
    END IF;
END
$$;

-- Sets the title of an entity that is still there.
CREATE FUNCTION directory_api_v1._graph_set_title(p_id uuid, p_title text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_state text := directory_api_v1._graph_lock(p_id);
BEGIN
    IF v_state NOT IN ('merged', 'erased', 'purged') THEN
        UPDATE graph.entity SET title = p_title, updated_at = now() WHERE id = p_id;
    END IF;
END
$$;

-- Moves an entity to `p_to` when its state is one of `p_from`; another state, or no entity,
-- means that another step did it already.
CREATE FUNCTION directory_api_v1._graph_set_state(p_id uuid, p_from text[], p_to text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF directory_api_v1._graph_lock(p_id) = ANY(p_from) THEN
        UPDATE graph.entity SET state = p_to, updated_at = now() WHERE id = p_id;
    END IF;
END
$$;

-- Purges a deleted entity: its links and mentions go, the row stays as a marker.
CREATE FUNCTION directory_api_v1._graph_purge(p_who directory_api_v1.writer, p_id uuid) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_links jsonb;
BEGIN
    PERFORM directory_api_v1._graph_lock_after_mentions(ARRAY[p_id], ARRAY[p_id]);
    IF directory_api_v1._graph_lock(p_id) IS DISTINCT FROM 'deleted' THEN
        RETURN;
    END IF;
    WITH gone AS (DELETE FROM graph.link l WHERE l.from_id = p_id OR l.to_id = p_id RETURNING l)
    SELECT COALESCE(jsonb_agg(directory_api_v1._graph_link_json(g.l) ORDER BY (g.l).id), '[]')
        INTO v_links FROM gone g;
    PERFORM directory_api_v1._graph_link_events(p_who, 'graph.link.deleted', v_links);
    DELETE FROM graph.user_mention WHERE entity_id = p_id;
    UPDATE graph.entity SET state = 'purged', title = '', chip_state = NULL, updated_at = now()
    WHERE id = p_id;
    PERFORM directory_api_v1._graph_event(p_who, 'graph.entity.purged', p_id);
END
$$;

-- Merges one entity into another: links, mentions and aliases move, the loser stays as a marker
-- that points at the winner. Returns what changed, so that an undo can put it back.
CREATE FUNCTION directory_api_v1._graph_merge(
    p_who directory_api_v1.writer, p_loser uuid, p_winner uuid
) RETURNS jsonb
LANGUAGE plpgsql AS $$
DECLARE
    l graph.entity;
    w graph.entity;
    v_key text;
    v_derived jsonb;
    v_dropped jsonb;
    v_repointed jsonb;
    v_mentions jsonb := '[]';
    v_aliases jsonb;
    v_redirected jsonb;
    m graph.user_mention;
    v_copied bigint;
BEGIN
    PERFORM directory_api_v1._graph_lock_after_mentions(ARRAY[p_loser, p_winner], ARRAY[p_loser]);
    IF directory_api_v1._graph_lock(p_loser) IS NULL OR directory_api_v1._graph_lock(p_winner) IS NULL THEN
        PERFORM directory_api_v1._fail('not_found');
    END IF;
    SELECT * INTO l FROM graph.entity WHERE id = p_loser;
    SELECT * INTO w FROM graph.entity WHERE id = p_winner;
    IF w.state NOT IN ('active', 'archived') OR l.state NOT IN ('active', 'archived', 'deleted')
        OR EXISTS (SELECT 1 FROM graph.entity WHERE parent_id = p_loser) THEN
        PERFORM directory_api_v1._fail('conflict');
    END IF;
    IF l.entity_type <> w.entity_type THEN
        PERFORM directory_api_v1._fail('validation_failed');
    END IF;
    v_key := l.prefix || '-' || l.number;

    -- What the loser's own columns and text link to goes with them.
    WITH gone AS (
        DELETE FROM graph.link k WHERE k.from_id = p_loser
            AND (k.source LIKE 'fk:%' OR k.source LIKE 'mention:%') RETURNING k)
    SELECT COALESCE(jsonb_agg(directory_api_v1._graph_link_json(g.k) ORDER BY (g.k).id), '[]')
        INTO v_derived FROM gone g;
    PERFORM directory_api_v1._graph_link_events(p_who, 'graph.link.deleted', v_derived);

    -- A link that would point at itself, or that the winner has already, goes too.
    WITH moved AS (
        SELECT k.id, k.kind, k.source, k.anchor_key, d."symmetric" AS sym,
            CASE WHEN k.from_id = p_loser THEN p_winner ELSE k.from_id END AS f,
            CASE WHEN k.to_id = p_loser THEN p_winner ELSE k.to_id END AS t
        FROM graph.link k JOIN graph.link_kind d ON d.kind = k.kind
        WHERE k.from_id = p_loser OR k.to_id = p_loser
    ), oriented AS (
        SELECT id, kind, source, anchor_key, CASE WHEN sym AND f > t THEN t ELSE f END AS nf,
            CASE WHEN sym AND f > t THEN f ELSE t END AS nt FROM moved
    ), gone AS (
        DELETE FROM graph.link k WHERE k.id IN (
            SELECT o.id FROM oriented o WHERE o.nf = o.nt OR EXISTS (
                SELECT 1 FROM graph.link x WHERE x.from_id = o.nf AND x.to_id = o.nt
                    AND x.kind = o.kind AND x.source = o.source AND x.anchor_key = o.anchor_key
                    AND x.id <> o.id))
        RETURNING k)
    SELECT COALESCE(jsonb_agg(directory_api_v1._graph_link_json(g.k) ORDER BY (g.k).id), '[]')
        INTO v_dropped FROM gone g;
    PERFORM directory_api_v1._graph_link_events(p_who, 'graph.link.deleted', v_dropped);

    -- The rest keeps its id; a link without a direction keeps its ends in order.
    WITH moved AS (
        SELECT k.id, d."symmetric" AS sym, k.from_id AS from_before, k.to_id AS to_before,
            CASE WHEN k.from_id = p_loser THEN p_winner ELSE k.from_id END AS f,
            CASE WHEN k.to_id = p_loser THEN p_winner ELSE k.to_id END AS t
        FROM graph.link k JOIN graph.link_kind d ON d.kind = k.kind
        WHERE k.from_id = p_loser OR k.to_id = p_loser
    ), done AS (
        UPDATE graph.link k SET
            from_id = CASE WHEN o.sym AND o.f > o.t THEN o.t ELSE o.f END,
            to_id = CASE WHEN o.sym AND o.f > o.t THEN o.f ELSE o.t END
        FROM moved o WHERE k.id = o.id
        RETURNING k.id, o.from_before, o.to_before, k.from_id AS from_after, k.to_id AS to_after)
    SELECT COALESCE(jsonb_agg(to_jsonb(d) ORDER BY d.id), '[]') INTO v_repointed FROM done d;

    FOR m IN DELETE FROM graph.user_mention WHERE entity_id = p_loser RETURNING * LOOP
        INSERT INTO graph.user_mention (entity_id, user_id, field, created_at)
        VALUES (p_winner, m.user_id, m.field, m.created_at) ON CONFLICT DO NOTHING;
        GET DIAGNOSTICS v_copied = ROW_COUNT;
        v_mentions := v_mentions || jsonb_build_object('user_id', m.user_id, 'field', m.field,
            'created_at', directory_api_v1._instant(m.created_at), 'copied', v_copied = 1);
    END LOOP;
    WITH moved AS (
        UPDATE graph.alias SET entity_id = p_winner WHERE entity_id = p_loser RETURNING alias)
    SELECT COALESCE(jsonb_agg(a.alias ORDER BY a.alias), '[]') INTO v_aliases FROM moved a;
    INSERT INTO graph.alias (alias, entity_id, reason) VALUES (v_key, p_winner, 'merged');
    WITH moved AS (
        UPDATE graph.entity SET merged_into = p_winner, updated_at = now()
        WHERE merged_into = p_loser RETURNING id)
    SELECT COALESCE(jsonb_agg(e.id ORDER BY e.id), '[]') INTO v_redirected FROM moved e;
    UPDATE graph.entity SET state = 'merged', merged_into = p_winner, title = '', chip_state = NULL,
        updated_at = now() WHERE id = p_loser;
    PERFORM directory_api_v1._graph_pair_event(p_who, 'graph.entity.merged', p_loser, p_winner);
    RETURN jsonb_build_object('loser_state', l.state, 'loser_title', l.title,
        'loser_chip_state', l.chip_state, 'repointed', v_repointed,
        'removed_links', v_derived || v_dropped, 'moved_aliases', v_aliases, 'merged_alias', v_key,
        'redirected', v_redirected, 'user_mentions', v_mentions);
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
