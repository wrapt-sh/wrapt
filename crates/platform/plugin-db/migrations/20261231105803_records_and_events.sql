-- Records, links, events and the audit trail for plugins.
--
-- These functions are the one way to write `graph.*`, `events.outbox` and, for plugins,
-- `audit.entry`: the server's own code calls them too. What a caller may see is decided before the
-- call, in one place in the server's code (`wrapt-authz`): `source_resolve` gives the columns that
-- decide, and never a title. Here is checked again what must hold in the tables: whose record it
-- is, its state, the kind of a link.
--
-- `p_origin` says who writes: {"actor", "user_id", "correlation_id", "causation_id",
-- "traceparent"}. Every change of the graph writes its `graph.*` event in the same transaction.
-- While the server itself is logged in, "silent": true turns these events off, also when it acts for
-- a foundation. A plugin cannot turn them off.
--
-- Order of locks: a caller locks its own row first, then records in the order of their ids.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- ---- events ----------------------------------------------------------------------------------

-- Writes events in the order of the list and returns their ids. One event: {"type", "module",
-- "schema_version", "actor", "subject_ref", "subject_id", "subject_version", "payload", "acl",
-- "causation_id", "facets", "client_key", "traceparent", "correlation_id"}. A plugin publishes
-- only types that start with a module of its own; "module" is then the first part of the type.
CREATE FUNCTION wrapt_foundation_v1.event_publish(p_owner text, p_events jsonb) RETURNS uuid[]
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_trusted boolean := wrapt_foundation_v1._trusted(v_owner);
    v_ids uuid[];
BEGIN
    IF NOT v_trusted AND EXISTS (
        SELECT 1 FROM jsonb_array_elements(p_events) e
        WHERE wrapt_foundation_v1._may(v_owner, 'module', split_part(e.value->>'type', '.', 1)) IS NOT TRUE
    ) THEN
        PERFORM wrapt_foundation_v1._refuse('publish an event of another module');
    END IF;
    WITH written AS (
        INSERT INTO events.outbox (id, type, schema_version, module, actor, subject_ref, subject_id,
            subject_version, payload, acl, causation_id, facets, client_key, traceparent,
            correlation_id)
        SELECT wrapt_foundation_v1.next_id(), d.type, d.schema_version,
            CASE WHEN v_trusted THEN d.module ELSE split_part(d.type, '.', 1) END,
            d.actor, d.subject_ref, d.subject_id, d.subject_version, d.payload, d.acl,
            d.causation_id, d.facets, d.client_key, d.traceparent, d.correlation_id
        FROM ROWS FROM (jsonb_to_recordset(p_events) AS (type text, module text,
            schema_version smallint, actor jsonb, subject_ref text, subject_id uuid,
            subject_version bigint, payload jsonb, acl jsonb, causation_id uuid, facets jsonb,
            client_key text, traceparent text, correlation_id uuid)) WITH ORDINALITY AS d
        ORDER BY d.ordinality
        RETURNING id
    )
    SELECT array_agg(w.id ORDER BY w.id) INTO v_ids FROM written w;
    RETURN COALESCE(v_ids, '{}');
END
$$;

-- Deletes the events of a module that nobody has seen yet: the purge of a plugin. Returns how many.
CREATE FUNCTION wrapt_foundation_v1.event_drop_unpublished(p_owner text, p_module text)
RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_gone bigint;
BEGIN
    IF NOT wrapt_foundation_v1._may(wrapt_foundation_v1._enter(p_owner), 'module', p_module) THEN
        PERFORM wrapt_foundation_v1._refuse('drop events of another module');
    END IF;
    DELETE FROM events.outbox o WHERE o.module = p_module AND o.feed_seq IS NULL;
    GET DIAGNOSTICS v_gone = ROW_COUNT;
    RETURN v_gone;
END
$$;

-- One line of the audit trail: {"category", "action", "actor", "actor_user_id", "agent_ref",
-- "subject_ref", "subject_id", "outcome", "ip", "user_agent", "request_id", "correlation_id",
-- "event_id", "details"}. The action of a plugin starts with a module of its own.
CREATE FUNCTION wrapt_foundation_v1._audit(p_entry jsonb) RETURNS uuid
LANGUAGE plpgsql AS $$
DECLARE
    v_id uuid := wrapt_foundation_v1.next_id();
BEGIN
    INSERT INTO audit.entry (id, category, action, actor, actor_user_id, agent_ref, subject_ref,
        subject_id, outcome, ip, user_agent, request_id, correlation_id, event_id, details)
    SELECT v_id, d.category, d.action, d.actor, d.actor_user_id, d.agent_ref, d.subject_ref,
        d.subject_id, d.outcome, d.ip, d.user_agent, d.request_id, d.correlation_id, d.event_id,
        COALESCE(d.details, '{}')
    FROM jsonb_to_record(p_entry) AS d(category text, action text, actor jsonb, actor_user_id uuid,
        agent_ref text, subject_ref text, subject_id uuid, outcome text, ip inet, user_agent text,
        request_id text, correlation_id uuid, event_id uuid, details jsonb);
    RETURN v_id;
END
$$;

CREATE FUNCTION wrapt_foundation_v1.audit_append(p_owner text, p_entry jsonb) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF wrapt_foundation_v1._may(wrapt_foundation_v1._enter(p_owner), 'module',
        split_part(p_entry->>'action', '.', 1)) IS NOT TRUE THEN
        PERFORM wrapt_foundation_v1._refuse('write an audit entry of another module');
    END IF;
    RETURN wrapt_foundation_v1._audit(p_entry);
END
$$;

-- ---- who may see an event of the graph -------------------------------------------------------
-- The same rules as `AclSnapshot` in `wrapt-events`; a test compares both.

-- Data classes in their canonical order, each once.
CREATE FUNCTION wrapt_foundation_v1._classes(p_names text[]) RETURNS text[]
LANGUAGE sql IMMUTABLE AS $$
    SELECT COALESCE(array_agg(c.name ORDER BY c.rank, c.name COLLATE "C"), '{}') FROM (
        SELECT DISTINCT n AS name, COALESCE(array_position(ARRAY['revenue', 'crm.pii',
            'recordings.private', 'analytics.pii', 'secrets'], n), 6) AS rank
        FROM unnest(p_names) n WHERE n IS NOT NULL
    ) c
$$;

-- A JSON list as a text array.
CREATE FUNCTION wrapt_foundation_v1._texts(p_list jsonb) RETURNS text[]
LANGUAGE sql IMMUTABLE AS $$
    SELECT COALESCE(array_agg(t.v ORDER BY t.o), '{}')
    FROM jsonb_array_elements_text(COALESCE(p_list, '[]')) WITH ORDINALITY AS t(v, o)
$$;

-- A moment as the server writes it in JSON.
CREATE FUNCTION wrapt_foundation_v1._instant(p_at timestamptz) RETURNS text
LANGUAGE sql STABLE AS $$
    SELECT rtrim(rtrim(to_char(p_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US'), '0'), '.') || 'Z'
$$;

-- The classes an `acl` asks for.
CREATE FUNCTION wrapt_foundation_v1._acl_classes(p_acl jsonb) RETURNS text[]
LANGUAGE sql IMMUTABLE AS $$
    SELECT wrapt_foundation_v1._classes(
        ARRAY[p_acl->>'data_class'] || wrapt_foundation_v1._texts(p_acl->'data_classes'))
$$;

-- The classes that count beside those of the contacts.
CREATE FUNCTION wrapt_foundation_v1._acl_besides(p_acl jsonb) RETURNS text[]
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE WHEN p_acl ? 'besides_contacts'
        THEN wrapt_foundation_v1._texts(p_acl->'besides_contacts')
        ELSE wrapt_foundation_v1._acl_classes(p_acl) END
$$;

-- An `acl` from its parts. An empty part is left out, as the server does.
CREATE FUNCTION wrapt_foundation_v1._acl(
    p_visibility text, p_principals uuid[], p_classes text[], p_project uuid, p_also uuid[],
    p_shared uuid[], p_contacts jsonb, p_besides text[]
) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$
    SELECT jsonb_build_object('visibility', p_visibility, 'principals', to_jsonb(p_principals),
            'data_class', p_classes[1])
        || CASE WHEN cardinality(p_classes) < 2 THEN '{}'::jsonb
            ELSE jsonb_build_object('data_classes', to_jsonb(p_classes)) END
        || CASE WHEN p_project IS NULL THEN '{}'::jsonb
            ELSE jsonb_build_object('project_id', p_project) END
        || CASE WHEN COALESCE(cardinality(p_also), 0) = 0 THEN '{}'::jsonb
            ELSE jsonb_build_object('also_projects', to_jsonb(p_also)) END
        || CASE WHEN COALESCE(cardinality(p_shared), 0) = 0 THEN '{}'::jsonb
            ELSE jsonb_build_object('shared_projects', to_jsonb(p_shared)) END
        || CASE WHEN p_contacts IS NULL THEN '{}'::jsonb
            ELSE jsonb_build_object('contacts', p_contacts) END
        || CASE WHEN p_besides = p_classes THEN '{}'::jsonb
            ELSE jsonb_build_object('besides_contacts', to_jsonb(p_besides)) END
$$;

-- Who may see two records at once.
CREATE FUNCTION wrapt_foundation_v1._acl_both(a jsonb, b jsonb) RETURNS jsonb
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    v_principals uuid[];
    v_projects uuid[];
    v_contacts jsonb;
BEGIN
    SELECT COALESCE(array_agg(DISTINCT p::uuid ORDER BY p::uuid), '{}') INTO v_principals
    FROM unnest(wrapt_foundation_v1._texts(a->'principals')) p
    WHERE p = ANY (wrapt_foundation_v1._texts(b->'principals'));
    SELECT COALESCE(array_agg(DISTINCT p::uuid ORDER BY p::uuid), '{}') INTO v_projects
    FROM unnest(ARRAY[a->>'project_id', b->>'project_id']
        || wrapt_foundation_v1._texts(a->'also_projects')
        || wrapt_foundation_v1._texts(b->'also_projects')) p
    WHERE p IS NOT NULL;
    SELECT jsonb_agg(t.v ORDER BY (t.v->>'id')::uuid, (t.v->>'project')::uuid NULLS FIRST,
        wrapt_foundation_v1._texts(t.v->'openers') COLLATE "C") INTO v_contacts
    FROM (SELECT v FROM jsonb_array_elements(COALESCE(a->'contacts', '[]')) v
          UNION SELECT v FROM jsonb_array_elements(COALESCE(b->'contacts', '[]')) v) t(v);
    RETURN wrapt_foundation_v1._acl(
        CASE WHEN a->>'visibility' = 'org' AND b->>'visibility' = 'org' THEN 'org' ELSE 'restricted' END,
        v_principals,
        wrapt_foundation_v1._classes(
            wrapt_foundation_v1._acl_classes(a) || wrapt_foundation_v1._acl_classes(b)),
        v_projects[1], v_projects[2:], NULL, v_contacts,
        wrapt_foundation_v1._classes(
            wrapt_foundation_v1._acl_besides(a) || wrapt_foundation_v1._acl_besides(b)));
END
$$;

-- ---- history ---------------------------------------------------------------------------------

-- Whether the plugin writes the history lines of an event, and may read it at all when it is about
-- people: its own events, and people mentioned in its own records.
CREATE FUNCTION wrapt_foundation_v1._describes(p_owner text, p_type text, p_subject uuid)
RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN p_type = 'graph.user.mentioned' THEN wrapt_foundation_v1._trusted(p_owner)
            OR EXISTS (SELECT 1 FROM graph.entity e WHERE e.id = p_subject
                AND wrapt_foundation_v1._owns(p_owner, e.prefix, e.module))
        ELSE wrapt_foundation_v1._may(p_owner, 'module', split_part(p_type, '.', 1)) END
$$;

-- The newest line that a line of this event may be merged into: about the same record, with the
-- same merge key, by the same actor, for the same readers and at most five minutes older. It stays
-- locked until the transaction ends. No row: the event gets a line of its own.
CREATE FUNCTION wrapt_foundation_v1.activity_last(p_owner text, p_event uuid, p_key text)
RETURNS TABLE (id uuid, event_id uuid, occurred_at timestamptz, subject_id uuid, subject_ref text,
    related_ids uuid[], actor jsonb, actor_user_id uuid, kind text, data jsonb, summary text,
    notable boolean, coalesce_key text, visibility text, acl_principals uuid[], data_class text,
    data_classes text[])
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    o record;
    a record;
BEGIN
    SELECT x.type, x.occurred_at, x.subject_id, x.actor, x.acl INTO o
    FROM events.outbox x WHERE x.id = p_event;
    IF NOT FOUND OR wrapt_foundation_v1._describes(v_owner, o.type, o.subject_id) IS NOT TRUE THEN
        PERFORM wrapt_foundation_v1._refuse('describe this event');
    END IF;
    SELECT x.* INTO a FROM events.activity x
    WHERE x.subject_id = o.subject_id AND x.coalesce_key = p_key
        AND x.occurred_at <= o.occurred_at AND x.occurred_at > o.occurred_at - interval '5 minutes'
    ORDER BY x.occurred_at DESC, x.id DESC LIMIT 1 FOR UPDATE;
    IF NOT FOUND OR a.actor <> o.actor OR a.visibility <> o.acl->>'visibility'
        OR wrapt_foundation_v1._sorted(a.acl_principals)
            <> wrapt_foundation_v1._sorted(wrapt_foundation_v1._texts(o.acl->'principals')::uuid[])
        OR a.data_class IS DISTINCT FROM o.acl->>'data_class'
        OR wrapt_foundation_v1._classes(a.data_classes) <> wrapt_foundation_v1._acl_classes(o.acl)
        -- A plugin merges only into lines of its own events.
        OR NOT (wrapt_foundation_v1._trusted(v_owner) OR EXISTS (SELECT 1 FROM events.outbox p
            WHERE p.id = a.event_id AND split_part(p.type, '.', 1) = split_part(o.type, '.', 1)))
    THEN
        RETURN;
    END IF;
    RETURN QUERY SELECT a.id, a.event_id, a.occurred_at, a.subject_id, a.subject_ref, a.related_ids,
        a.actor, a.actor_user_id, a.kind, a.data, a.summary, a.notable, a.coalesce_key, a.visibility,
        a.acl_principals, a.data_class, a.data_classes;
END
$$;

-- The lock on the history of one record: who writes a line that names the record takes it shared,
-- the purge of the record takes it exclusive while it leaves its mark (`wrapt-events`,
-- `CLOSE_HISTORY_SQL`).
CREATE FUNCTION wrapt_foundation_v1._history_key(p_id uuid) RETURNS bigint
LANGUAGE sql IMMUTABLE AS $$
    SELECT hashtextextended('wrapt.history:' || p_id, 0)
$$;

-- Writes the history lines of an event, all of them in one call: [{"kind", "summary", "data",
-- "related_ids", "notable", "coalesce_key", "into"}]. Who did it, when, to which record and who may
-- read it comes from the event. `into` is a line of `activity_last` that this one replaces, with
-- what both say. Returns one row per line written: its place in the list (from 0), its id and
-- whether it is new. No row for an event that has its lines already, and for a line that names a
-- record that is gone for good. A purge of a record it names waits for the transaction, or the
-- other way round.
CREATE FUNCTION wrapt_foundation_v1.activity_add(p_owner text, p_event uuid, p_lines jsonb)
RETURNS TABLE (line integer, id uuid, created boolean)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_line jsonb;
    v_related uuid[];
    v_also uuid[];
    v_key bigint;
    o record;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        -- It would not see the mark of a purge that it waited for.
        PERFORM wrapt_foundation_v1._fail('WP422', 'history is written in a READ COMMITTED transaction');
    END IF;
    SELECT x.type, x.occurred_at, x.subject_id, x.subject_ref, x.actor, x.acl INTO o
    FROM events.outbox x WHERE x.id = p_event;
    IF NOT FOUND OR wrapt_foundation_v1._describes(v_owner, o.type, o.subject_id) IS NOT TRUE THEN
        PERFORM wrapt_foundation_v1._refuse('describe this event');
    END IF;
    INSERT INTO events.processed_event (consumer, event_id) VALUES ('activity', p_event)
    ON CONFLICT DO NOTHING;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    v_also := wrapt_foundation_v1._texts(o.acl->'also_projects')::uuid[];
    -- Always in the order of the keys. The marks are read after it, each in a statement of its own.
    FOR v_key IN
        SELECT DISTINCT wrapt_foundation_v1._history_key(r.id) FROM (
            SELECT o.subject_id UNION ALL SELECT i.id::uuid
            FROM jsonb_array_elements(p_lines) l,
                unnest(wrapt_foundation_v1._texts(NULLIF(l.value->'related_ids', 'null'))) i(id)) r(id)
        ORDER BY 1
    LOOP
        PERFORM pg_advisory_xact_lock_shared(v_key);
    END LOOP;
    FOR v_line, line IN
        SELECT l.value, l.ordinality - 1 FROM jsonb_array_elements(p_lines) WITH ORDINALITY l
    LOOP
        v_related := wrapt_foundation_v1._texts(NULLIF(v_line->'related_ids', 'null'))::uuid[];
        CONTINUE WHEN EXISTS (SELECT 1 FROM events.activity_purged g
            WHERE g.entity_id = ANY (v_related || o.subject_id));
        id := (v_line->>'into')::uuid;
        created := id IS NULL;
        IF created THEN
            id := wrapt_foundation_v1.next_id();
            INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref,
                related_ids, actor, actor_user_id, kind, data, summary, notable, coalesce_key,
                visibility, acl_principals, data_class, data_classes, project_id, acl_projects)
            VALUES (activity_add.id, p_event, o.occurred_at, o.subject_id, o.subject_ref, v_related,
                o.actor, (o.actor->>'user_id')::uuid, v_line->>'kind', v_line->'data',
                v_line->>'summary', COALESCE((v_line->>'notable')::boolean, false),
                v_line->>'coalesce_key', o.acl->>'visibility',
                wrapt_foundation_v1._texts(o.acl->'principals')::uuid[], o.acl->>'data_class',
                wrapt_foundation_v1._acl_classes(o.acl), (o.acl->>'project_id')::uuid,
                -- An event about two records names the projects of both: a reader needs all.
                CASE WHEN v_also <> '{}' THEN wrapt_foundation_v1._sorted(
                    array_remove(v_also || (o.acl->>'project_id')::uuid, NULL)) END);
        ELSE
            IF NOT EXISTS (SELECT 1 FROM wrapt_foundation_v1.activity_last(
                p_owner, p_event, v_line->>'coalesce_key') l WHERE l.id = activity_add.id) THEN
                PERFORM wrapt_foundation_v1._refuse('merge into this line');
            END IF;
            UPDATE events.activity a SET data = v_line->'data', summary = v_line->>'summary',
                notable = COALESCE((v_line->>'notable')::boolean, false), related_ids = v_related,
                occurred_at = o.occurred_at, event_id = p_event
            WHERE a.id = activity_add.id;
        END IF;
        RETURN NEXT;
    END LOOP;
END
$$;

-- ---- events of the graph ---------------------------------------------------------------------

-- A record as an event names it.
CREATE TYPE wrapt_foundation_v1.about AS (id uuid, reference text, acl jsonb);

CREATE FUNCTION wrapt_foundation_v1._about(p_id uuid) RETURNS wrapt_foundation_v1.about
LANGUAGE plpgsql STABLE AS $$
DECLARE
    e record;
    v_classes text[];
    v_contacts jsonb;
    v_about wrapt_foundation_v1.about;
BEGIN
    SELECT r.external_key, r.prefix, r.number, r.child_kind, r.child_number, r.visibility,
        r.acl_principals, r.data_class, r.data_classes, r.project_id, r.shared_project_ids,
        r.openers, p.number AS parent_number INTO e
    FROM graph.entity r LEFT JOIN graph.entity p ON p.id = r.parent_id WHERE r.id = p_id;
    IF NOT FOUND THEN
        PERFORM wrapt_foundation_v1._fail('WP404', 'there is no such record');
    END IF;
    v_classes := CASE WHEN e.data_class IS NULL AND e.data_classes = '{}' THEN '{}'
        ELSE wrapt_foundation_v1._classes(e.data_class || e.data_classes) END;
    IF e.openers IS NOT NULL THEN
        v_contacts := jsonb_build_array(jsonb_build_object('id', p_id, 'openers', to_jsonb(e.openers))
            || CASE WHEN e.project_id IS NULL THEN '{}'::jsonb
                ELSE jsonb_build_object('project', e.project_id) END);
    END IF;
    v_about.id := p_id;
    v_about.reference := COALESCE(e.external_key, e.prefix || '-' || COALESCE(e.parent_number, e.number)
        || COALESCE('/' || e.child_kind || '-' || e.child_number, ''));
    v_about.acl := wrapt_foundation_v1._acl(e.visibility, e.acl_principals, v_classes, e.project_id,
        NULL,
        CASE WHEN e.shared_project_ids = '{}' THEN NULL ELSE ARRAY(
            SELECT DISTINCT s FROM unnest(e.shared_project_ids) s
            WHERE s IS DISTINCT FROM e.project_id ORDER BY s) END,
        v_contacts, CASE WHEN v_contacts IS NULL THEN v_classes ELSE '{}' END);
    RETURN v_about;
END
$$;

-- Whether this call writes events; checks that the origin says who writes. Who is logged in decides
-- about silence, not for whom the call acts.
CREATE FUNCTION wrapt_foundation_v1._loud(p_origin jsonb) RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    IF p_origin->'silent' = 'true'::jsonb
        AND wrapt_foundation_v1._trusted(wrapt_foundation_v1.session_owner()) THEN
        RETURN false;
    END IF;
    IF COALESCE(jsonb_typeof(p_origin->'actor'), 'null') <> 'object'
        OR p_origin->>'user_id' IS NULL OR p_origin->>'correlation_id' IS NULL THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'the origin does not say who writes');
    END IF;
    RETURN true;
END
$$;

CREATE FUNCTION wrapt_foundation_v1._graph_event(
    p_origin jsonb, p_type text, p_subject wrapt_foundation_v1.about, p_payload jsonb, p_acl jsonb
) RETURNS void
LANGUAGE sql AS $$
    INSERT INTO events.outbox (id, type, schema_version, module, actor, subject_ref, subject_id,
        payload, acl, causation_id, traceparent, correlation_id)
    VALUES (wrapt_foundation_v1.next_id(), p_type, 1, 'graph', p_origin->'actor',
        (p_subject).reference, (p_subject).id, p_payload, p_acl,
        (p_origin->>'causation_id')::uuid, p_origin->>'traceparent',
        (p_origin->>'correlation_id')::uuid)
$$;

-- An event about one record.
CREATE FUNCTION wrapt_foundation_v1._record_event(
    p_origin jsonb, p_type text, p_id uuid, p_payload jsonb
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_about wrapt_foundation_v1.about := wrapt_foundation_v1._about(p_id);
BEGIN
    PERFORM wrapt_foundation_v1._graph_event(p_origin, p_type, v_about, p_payload, v_about.acl);
END
$$;

-- `graph.entity.merged` and `graph.entity.unmerged`.
CREATE FUNCTION wrapt_foundation_v1._pair_event(
    p_origin jsonb, p_type text, p_loser uuid, p_winner uuid
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    l wrapt_foundation_v1.about := wrapt_foundation_v1._about(p_loser);
    w wrapt_foundation_v1.about := wrapt_foundation_v1._about(p_winner);
BEGIN
    PERFORM wrapt_foundation_v1._graph_event(p_origin, p_type, l, jsonb_build_object(
        'loser', jsonb_build_object('id', l.id, 'ref', l.reference),
        'winner', jsonb_build_object('id', w.id, 'ref', w.reference)),
        wrapt_foundation_v1._acl_both(l.acl, w.acl));
END
$$;

-- `graph.link.created` and `graph.link.deleted`.
CREATE FUNCTION wrapt_foundation_v1._link_event(
    p_origin jsonb, p_type text, p_id uuid, p_from uuid, p_to uuid, p_kind text, p_source text
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    f wrapt_foundation_v1.about := wrapt_foundation_v1._about(p_from);
    t wrapt_foundation_v1.about := wrapt_foundation_v1._about(p_to);
BEGIN
    PERFORM wrapt_foundation_v1._graph_event(p_origin, p_type, f, jsonb_build_object(
        'link_id', p_id, 'kind', p_kind, 'source', p_source,
        'from', jsonb_build_object('id', f.id, 'ref', f.reference),
        'to', jsonb_build_object('id', t.id, 'ref', t.reference)),
        wrapt_foundation_v1._acl_both(f.acl, t.acl));
END
$$;

-- ---- finding records -------------------------------------------------------------------------

-- Finds records by reference: `T-12`, `M-3/part-2`, `space:id`. An old key leads to the record
-- that has it now, and `survivor` to the one it was merged into, if any. No row: no such record.
-- It says nothing else about the record.
CREATE FUNCTION wrapt_foundation_v1.source_find(p_refs text[])
RETURNS TABLE (reference text, id uuid, via_alias boolean, survivor uuid)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_key text[];
    v_hop uuid;
    v_next uuid;
BEGIN
    PERFORM wrapt_foundation_v1._enter(NULL);
    FOR reference IN SELECT DISTINCT r FROM unnest(p_refs) r LOOP
        id := NULL;
        via_alias := false;
        v_key := regexp_match(reference, '^([A-Z]{1,4})-([0-9]{1,18})(?:/([a-z][a-z0-9_]*)-([0-9]{1,18}))?$');
        IF v_key IS NULL THEN
            SELECT e.id INTO id FROM graph.entity e WHERE e.external_key = reference;
        ELSIF v_key[3] IS NOT NULL THEN
            SELECT c.id INTO id FROM graph.entity p JOIN graph.entity c ON c.parent_id = p.id
                AND c.child_kind = v_key[3] AND c.child_number = v_key[4]::bigint
            WHERE p.prefix = v_key[1] AND p.number = v_key[2]::bigint;
        ELSE
            SELECT e.id INTO id FROM graph.entity e
            WHERE e.prefix = v_key[1] AND e.number = v_key[2]::bigint;
            IF id IS NULL THEN
                SELECT a.entity_id INTO id FROM graph.alias a WHERE a.alias = reference;
                via_alias := id IS NOT NULL;
            END IF;
        END IF;
        CONTINUE WHEN id IS NULL;
        survivor := id;
        FOR v_round IN 0..8 LOOP
            SELECT e.merged_into INTO v_next FROM graph.entity e WHERE e.id = survivor;
            EXIT WHEN v_next IS NULL;
            survivor := CASE WHEN v_round = 8 THEN NULL ELSE v_next END;
        END LOOP;
        RETURN NEXT;
    END LOOP;
END
$$;

-- What decides about access to these records, in the order of their ids: kind, state and access
-- columns. Never a title. `p_lock` is 'none', 'share', 'no_key_update' or 'update' and holds
-- until the transaction ends. A plugin locks records of others only with 'share'. Its statements
-- always read by id, so they keep one plan: planning them again took longer than running them.
CREATE FUNCTION wrapt_foundation_v1.source_resolve(p_owner text, p_ids uuid[], p_lock text)
RETURNS TABLE (id uuid, prefix text, number bigint, external_key text, parent_id uuid,
    child_kind text, child_number bigint, parent_number bigint, module text, entity_type text,
    state text, merged_into uuid, visibility text, acl_principals uuid[], data_class text,
    data_classes text[], project_id uuid, shared_project_ids uuid[], openers text[])
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
    SET plan_cache_mode = force_generic_plan AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
BEGIN
    IF p_lock IN ('update', 'no_key_update') THEN
        IF NOT wrapt_foundation_v1._trusted(v_owner) AND EXISTS (
            SELECT 1 FROM graph.entity e WHERE e.id = ANY (p_ids)
                AND NOT wrapt_foundation_v1._owns(v_owner, e.prefix, e.module)) THEN
            PERFORM wrapt_foundation_v1._refuse('lock the record of another module for a change');
        END IF;
        IF p_lock = 'update' THEN
            PERFORM 1 FROM graph.entity e WHERE e.id = ANY (p_ids) ORDER BY e.id FOR UPDATE;
        ELSE
            PERFORM 1 FROM graph.entity e WHERE e.id = ANY (p_ids) ORDER BY e.id FOR NO KEY UPDATE;
        END IF;
    ELSIF p_lock = 'share' THEN
        PERFORM 1 FROM graph.entity e WHERE e.id = ANY (p_ids) ORDER BY e.id FOR SHARE;
    ELSIF p_lock IS DISTINCT FROM 'none' THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'unknown lock');
    END IF;
    RETURN QUERY
        SELECT e.id, e.prefix, e.number, e.external_key, e.parent_id, e.child_kind, e.child_number,
            p.number, e.module, e.entity_type, e.state, e.merged_into, e.visibility,
            e.acl_principals, e.data_class, e.data_classes, e.project_id, e.shared_project_ids,
            e.openers
        FROM graph.entity e LEFT JOIN graph.entity p ON p.id = e.parent_id
        WHERE e.id = ANY (p_ids) ORDER BY e.id;
END
$$;

-- ---- records ---------------------------------------------------------------------------------

-- Locks own records for a change, in the order of their ids, and checks that all of them are
-- there and in one of the states.
CREATE FUNCTION wrapt_foundation_v1._own_for_update(p_owner text, p_ids uuid[], p_states text[])
RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    e record;
    v_found bigint := 0;
BEGIN
    FOR e IN SELECT r.id, r.prefix, r.module, r.state FROM graph.entity r
        WHERE r.id = ANY (p_ids) ORDER BY r.id FOR UPDATE
    LOOP
        IF NOT wrapt_foundation_v1._owns(p_owner, e.prefix, e.module) THEN
            PERFORM wrapt_foundation_v1._refuse('change the record of another module');
        END IF;
        IF NOT e.state = ANY (p_states) THEN
            PERFORM wrapt_foundation_v1._fail('WP409', format('record %s is %s', e.id, e.state));
        END IF;
        v_found := v_found + 1;
    END LOOP;
    IF v_found <> (SELECT count(DISTINCT i) FROM unnest(p_ids) i) THEN
        PERFORM wrapt_foundation_v1._fail('WP404', 'there is no such record');
    END IF;
END
$$;

CREATE FUNCTION wrapt_foundation_v1._check_words(p_title text, p_chip_state text) RETURNS void
LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN
    IF p_title IS NULL OR char_length(p_title) NOT BETWEEN 1 AND 500 THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'a title has 1 to 500 characters');
    END IF;
    IF p_chip_state !~ '^[a-z][a-z0-9_]{0,31}$' THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'a chip state is one short word');
    END IF;
END
$$;

-- Principals without repeats, in order.
CREATE FUNCTION wrapt_foundation_v1._sorted(p_ids uuid[]) RETURNS uuid[]
LANGUAGE sql IMMUTABLE AS $$ SELECT ARRAY(SELECT DISTINCT i FROM unnest(p_ids) i ORDER BY i) $$;

-- The next number of a key prefix of the plugin.
CREATE FUNCTION wrapt_foundation_v1.key_next(p_owner text, p_prefix text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT wrapt_foundation_v1._may(wrapt_foundation_v1._enter(p_owner), 'prefix', p_prefix) THEN
        PERFORM wrapt_foundation_v1._refuse('use the key prefix of another module');
    END IF;
    IF p_prefix !~ '^[A-Z]{1,4}$' THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'a key prefix is one to four capital letters');
    END IF;
    RETURN nextval(('graph.key_seq_' || lower(p_prefix))::regclass);
END
$$;

-- Adds a record: {"id", "title", "chip_state", "visibility", "principals", "data_class",
-- "data_classes", "project_id"} and one of
--   "prefix"                       a record with a key of its own (`T-12`)
--   "parent_id", "child_kind"      a part of an own record (`M-3/part-2`), in its project
--   "external_key"                 `space:id` in a namespace of the plugin, with "entity_type"
-- Returns the number of the key or of the part. "module" and "entity_type" are fixed by the
-- prefix for a plugin; the server gives them.
CREATE FUNCTION wrapt_foundation_v1.entity_add(p_owner text, p_entity jsonb) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_trusted boolean := wrapt_foundation_v1._trusted(v_owner);
    d record;
    k record;
    v_parent record;
    v_number bigint;
BEGIN
    SELECT * INTO d FROM jsonb_to_record(p_entity) AS x(id uuid, module text, entity_type text,
        prefix text, parent_id uuid, child_kind text, external_key text, title text,
        chip_state text, visibility text, principals uuid[], data_class text, data_classes text[],
        project_id uuid);
    PERFORM wrapt_foundation_v1._check_words(d.title, d.chip_state);
    IF d.parent_id IS NOT NULL THEN
        SELECT r.prefix, r.module, r.state, r.project_id, r.number INTO v_parent
        FROM graph.entity r WHERE r.id = d.parent_id FOR SHARE;
        IF NOT FOUND THEN
            PERFORM wrapt_foundation_v1._fail('WP404', 'there is no such parent record');
        ELSIF NOT wrapt_foundation_v1._owns(v_owner, v_parent.prefix, v_parent.module) THEN
            PERFORM wrapt_foundation_v1._refuse('add a part to the record of another module');
        ELSIF v_parent.state NOT IN ('active', 'archived') OR v_parent.number IS NULL THEN
            PERFORM wrapt_foundation_v1._fail('WP409', format('record %s takes no parts', d.parent_id));
        END IF;
        d.prefix := v_parent.prefix;
        d.project_id := v_parent.project_id;
    END IF;
    IF NOT v_trusted THEN
        IF d.external_key IS NOT NULL THEN
            IF NOT wrapt_foundation_v1._may(v_owner, 'namespace', split_part(d.external_key, ':', 1)) THEN
                PERFORM wrapt_foundation_v1._refuse('use the key namespace of another module');
            ELSIF NOT wrapt_foundation_v1._may(v_owner, 'module', d.module) THEN
                PERFORM wrapt_foundation_v1._refuse('add a record of another module');
            END IF;
        ELSE
            IF wrapt_foundation_v1._may(v_owner, 'prefix', d.prefix) IS NOT TRUE THEN
                PERFORM wrapt_foundation_v1._refuse('use the key prefix of another module');
            END IF;
            SELECT x.module, x.entity_type, x.children INTO k FROM graph.prefix x WHERE x.prefix = d.prefix;
            IF d.child_kind IS NOT NULL AND NOT d.child_kind = ANY (k.children) THEN
                PERFORM wrapt_foundation_v1._fail('WP422', 'this prefix has no such parts');
            END IF;
            d.module := k.module;
            d.entity_type := k.entity_type || COALESCE('_' || d.child_kind, '');
        END IF;
    END IF;
    IF d.parent_id IS NOT NULL THEN
        INSERT INTO graph.child_counter AS c (parent_id, child_kind, next)
        VALUES (d.parent_id, d.child_kind, 1)
        ON CONFLICT (parent_id, child_kind) DO UPDATE SET next = c.next + 1 RETURNING next INTO v_number;
    ELSIF d.external_key IS NULL THEN
        v_number := wrapt_foundation_v1.key_next(p_owner, d.prefix);
    END IF;
    INSERT INTO graph.entity (id, prefix, number, external_key, parent_id, child_kind, child_number,
        module, entity_type, title, chip_state, visibility, acl_principals, data_class,
        data_classes, project_id)
    VALUES (d.id, d.prefix, CASE WHEN d.parent_id IS NULL THEN v_number END, d.external_key,
        d.parent_id, d.child_kind, CASE WHEN d.parent_id IS NOT NULL THEN v_number END,
        d.module, d.entity_type, d.title, d.chip_state, d.visibility,
        wrapt_foundation_v1._sorted(d.principals), d.data_class,
        COALESCE(d.data_classes, CASE WHEN d.data_class IS NULL THEN '{}' ELSE ARRAY[d.data_class] END),
        d.project_id);
    RETURN v_number;
END
$$;

-- Changes own records. The patch has only what changes: "title", "chip_state" (null clears it)
-- and "acl": {"visibility", "principals", "data_class", "data_classes"}; without "data_classes" the
-- record keeps the ones it has while they still hold the main one. Returns the records whose access
-- changed; each gets the event `graph.entity.acl_changed`.
CREATE FUNCTION wrapt_foundation_v1.entity_set(
    p_owner text, p_ids uuid[], p_patch jsonb, p_origin jsonb
) RETURNS uuid[]
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
    SET plan_cache_mode = force_generic_plan AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
    v_acl jsonb := NULLIF(p_patch->'acl', 'null'::jsonb);
    v_visibility text := v_acl->>'visibility';
    v_principals uuid[] := wrapt_foundation_v1._sorted(
        wrapt_foundation_v1._texts(v_acl->'principals')::uuid[]);
    v_class text := v_acl->>'data_class';
    v_classes text[] := CASE WHEN jsonb_typeof(v_acl->'data_classes') = 'array'
        THEN wrapt_foundation_v1._texts(v_acl->'data_classes') END;
    v_changed uuid[] := '{}';
    v_id uuid;
BEGIN
    PERFORM wrapt_foundation_v1._check_words(
        CASE WHEN p_patch ? 'title' THEN p_patch->>'title' ELSE '-' END, p_patch->>'chip_state');
    PERFORM wrapt_foundation_v1._own_for_update(v_owner, p_ids, ARRAY['active', 'archived', 'deleted']);
    IF v_acl IS NOT NULL THEN
        v_changed := ARRAY(SELECT e.id FROM graph.entity e WHERE e.id = ANY (p_ids)
            AND (e.visibility <> v_visibility OR e.data_class IS DISTINCT FROM v_class
                OR e.data_classes <> v_classes
                OR wrapt_foundation_v1._sorted(e.acl_principals) <> v_principals) ORDER BY e.id);
    END IF;
    UPDATE graph.entity e SET
        title = CASE WHEN p_patch ? 'title' THEN p_patch->>'title' ELSE e.title END,
        chip_state = CASE WHEN p_patch ? 'chip_state' THEN p_patch->>'chip_state' ELSE e.chip_state END,
        visibility = COALESCE(v_visibility, e.visibility),
        acl_principals = CASE WHEN v_acl IS NULL THEN e.acl_principals ELSE v_principals END,
        data_class = CASE WHEN v_acl IS NULL THEN e.data_class ELSE v_class END,
        data_classes = CASE WHEN v_acl IS NULL THEN e.data_classes
            WHEN v_classes IS NOT NULL THEN v_classes
            WHEN v_class IS NULL THEN '{}'
            WHEN v_class = ANY (e.data_classes) THEN e.data_classes
            ELSE ARRAY[v_class] END,
        updated_at = now()
    WHERE e.id = ANY (p_ids);
    IF v_loud THEN
        FOREACH v_id IN ARRAY v_changed LOOP
            PERFORM wrapt_foundation_v1._record_event(p_origin, 'graph.entity.acl_changed', v_id, '{}');
        END LOOP;
    END IF;
    RETURN v_changed;
END
$$;

-- Moves own records, and their parts, to a project. Returns how many rows changed.
CREATE FUNCTION wrapt_foundation_v1.entity_project_set(p_owner text, p_ids uuid[], p_project uuid)
RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_changed bigint;
BEGIN
    PERFORM wrapt_foundation_v1._own_for_update(wrapt_foundation_v1._enter(p_owner), p_ids,
        ARRAY['active', 'archived', 'deleted']);
    UPDATE graph.entity e SET project_id = p_project, updated_at = now()
    WHERE (e.id = ANY (p_ids) OR e.parent_id = ANY (p_ids)) AND e.project_id IS DISTINCT FROM p_project;
    GET DIAGNOSTICS v_changed = ROW_COUNT;
    RETURN v_changed;
END
$$;

-- Shares an own record with more projects than its own. An empty list ends the sharing, also of a
-- record that is gone. Returns whether something changed.
CREATE FUNCTION wrapt_foundation_v1.entity_share_set(
    p_owner text, p_id uuid, p_projects uuid[], p_origin jsonb
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
    v_state text;
BEGIN
    PERFORM wrapt_foundation_v1._own_for_update(v_owner, ARRAY[p_id], CASE WHEN p_projects = '{}'
        THEN ARRAY['active', 'archived', 'deleted', 'merged', 'erased', 'purged']
        ELSE ARRAY['active', 'archived', 'deleted'] END);
    UPDATE graph.entity e SET updated_at = now(), shared_project_ids = s.list
    FROM (SELECT ARRAY(SELECT DISTINCT p FROM unnest(p_projects) p WHERE p IS DISTINCT FROM
        (SELECT h.project_id FROM graph.entity h WHERE h.id = p_id) ORDER BY p)) AS s(list)
    WHERE e.id = p_id AND e.shared_project_ids IS DISTINCT FROM s.list RETURNING e.state INTO v_state;
    IF v_state IS NULL THEN
        RETURN false;
    END IF;
    IF v_loud AND v_state IN ('active', 'archived', 'deleted') THEN
        PERFORM wrapt_foundation_v1._record_event(p_origin, 'graph.entity.acl_changed', p_id, '{}');
    END IF;
    RETURN true;
END
$$;

-- Sets through which plugins a contact opens (`plugin/module/class`). A contact that hears it for
-- the first time and opens through the CRM alone follows the rule it followed before: no event.
-- Returns 'same', 'changed' or 'quiet' (changed without an event).
CREATE FUNCTION wrapt_foundation_v1.entity_openers_set(
    p_owner text, p_id uuid, p_openers text[], p_origin jsonb
) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
    v_list text[] := ARRAY(SELECT DISTINCT o COLLATE "C" FROM unnest(p_openers) o ORDER BY 1);
    e record;
BEGIN
    SELECT r.prefix, r.module, r.state, r.openers INTO e FROM graph.entity r WHERE r.id = p_id
    FOR NO KEY UPDATE;
    IF NOT FOUND THEN
        PERFORM wrapt_foundation_v1._fail('WP404', 'there is no such record');
    ELSIF NOT wrapt_foundation_v1._owns(v_owner, e.prefix, e.module) THEN
        PERFORM wrapt_foundation_v1._refuse('change the record of another module');
    ELSIF e.state IN ('merged', 'erased', 'purged') OR e.openers = v_list THEN
        RETURN 'same';
    END IF;
    UPDATE graph.entity r SET openers = v_list, updated_at = now() WHERE r.id = p_id;
    IF e.openers IS NULL AND NOT EXISTS (SELECT 1 FROM unnest(v_list) o WHERE NOT starts_with(o, 'crm/')) THEN
        RETURN 'quiet';
    END IF;
    IF v_loud THEN
        PERFORM wrapt_foundation_v1._record_event(p_origin, 'graph.entity.acl_changed', p_id, '{}');
    END IF;
    RETURN 'changed';
END
$$;

-- Locks own records for a change of the links that point at `p_targets`: first the records whose
-- text mentions one of them, as a sync of mentions does, each time in the order of the ids.
CREATE FUNCTION wrapt_foundation_v1.entity_hold(p_owner text, p_ids uuid[], p_targets uuid[])
RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_locked uuid[] := '{}';
    v_fresh uuid[];
BEGIN
    IF NOT wrapt_foundation_v1._trusted(v_owner) AND EXISTS (
        SELECT 1 FROM graph.entity e WHERE e.id = ANY (p_ids || p_targets)
            AND NOT wrapt_foundation_v1._owns(v_owner, e.prefix, e.module)) THEN
        PERFORM wrapt_foundation_v1._refuse('lock the record of another module for a change');
    END IF;
    FOR v_round IN 0..3 LOOP
        v_fresh := ARRAY(SELECT DISTINCT l.from_id FROM graph.link l
            WHERE l.to_id = ANY (p_targets) AND l.source LIKE 'mention:%'
              AND NOT l.from_id = ANY (p_ids) AND NOT l.from_id = ANY (v_locked) ORDER BY l.from_id);
        EXIT WHEN v_round > 0 AND v_fresh = '{}';
        IF v_fresh <> '{}' THEN
            PERFORM 1 FROM graph.entity e WHERE e.id = ANY (v_fresh) ORDER BY e.id FOR UPDATE;
            v_locked := v_locked || v_fresh;
        END IF;
        IF v_round = 0 THEN
            PERFORM 1 FROM graph.entity e WHERE e.id = ANY (p_ids) ORDER BY e.id FOR UPDATE;
        END IF;
    END LOOP;
END
$$;

-- Moves own records to another state:
--   'archived'  from active
--   'deleted'   from active, archived
--   'active'    from archived, deleted
--   'purged'    from deleted: title, links and mentions go, the key stays taken
--   'erased'    from any state but purged and erased: aliases go as well
-- Returns the links that went.
CREATE FUNCTION wrapt_foundation_v1.entity_state(
    p_owner text, p_ids uuid[], p_state text, p_origin jsonb
) RETURNS TABLE (link_id uuid, from_id uuid, to_id uuid, kind text, source text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
    v_from text[] := CASE p_state WHEN 'archived' THEN ARRAY['active']
        WHEN 'deleted' THEN ARRAY['active', 'archived'] WHEN 'active' THEN ARRAY['archived', 'deleted']
        WHEN 'purged' THEN ARRAY['deleted'] WHEN 'erased' THEN ARRAY['active', 'archived', 'deleted', 'merged'] END;
    v_id uuid;
BEGIN
    IF v_from IS NULL THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'unknown state');
    END IF;
    IF p_state NOT IN ('purged', 'erased') THEN
        PERFORM wrapt_foundation_v1._own_for_update(v_owner, p_ids, v_from);
        UPDATE graph.entity e SET state = p_state, updated_at = now() WHERE e.id = ANY (p_ids);
        RETURN;
    END IF;
    PERFORM wrapt_foundation_v1.entity_hold(p_owner, p_ids, p_ids);
    PERFORM wrapt_foundation_v1._own_for_update(v_owner, p_ids, v_from);
    FOR link_id, from_id, to_id, kind, source IN
        WITH gone AS (DELETE FROM graph.link l WHERE l.from_id = ANY (p_ids) OR l.to_id = ANY (p_ids)
            RETURNING l.id, l.from_id, l.to_id, l.kind, l.source)
        SELECT g.id, g.from_id, g.to_id, g.kind, g.source FROM gone g ORDER BY g.id
    LOOP
        IF v_loud THEN
            PERFORM wrapt_foundation_v1._link_event(p_origin, 'graph.link.deleted', link_id, from_id, to_id, kind, source);
        END IF;
        RETURN NEXT;
    END LOOP;
    DELETE FROM graph.user_mention m WHERE m.entity_id = ANY (p_ids);
    DELETE FROM wrapt_foundation_v1.merged m WHERE m.loser = ANY (p_ids) OR m.winner = ANY (p_ids);
    IF p_state = 'erased' THEN
        DELETE FROM graph.alias a WHERE a.entity_id = ANY (p_ids);
    END IF;
    UPDATE graph.entity e SET state = p_state, merged_into = NULL, title = '', chip_state = NULL,
        updated_at = now() WHERE e.id = ANY (p_ids);
    IF v_loud AND p_state = 'purged' THEN
        FOREACH v_id IN ARRAY p_ids LOOP
            PERFORM wrapt_foundation_v1._record_event(p_origin, 'graph.entity.purged', v_id, '{}');
        END LOOP;
    END IF;
END
$$;

-- Gives an own record a second key from before its import (`OLD-7`). False when it is taken.
CREATE FUNCTION wrapt_foundation_v1.alias_add(p_owner text, p_alias text, p_id uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM graph.prefix p WHERE p.prefix = split_part(p_alias, '-', 1)) THEN
        PERFORM wrapt_foundation_v1._refuse('use a registered key prefix for an alias');
    END IF;
    PERFORM wrapt_foundation_v1._own_for_update(wrapt_foundation_v1._enter(p_owner), ARRAY[p_id],
        ARRAY['active', 'archived', 'deleted']);
    INSERT INTO graph.alias (alias, entity_id, reason) VALUES (p_alias, p_id, 'imported')
    ON CONFLICT DO NOTHING;
    RETURN FOUND;
END
$$;

-- ---- links -----------------------------------------------------------------------------------

-- Whether the plugin may make or remove a link of this kind between two records: a kind it owns,
-- or a shared kind it is approved for when one end is its own.
CREATE FUNCTION wrapt_foundation_v1._may_link(p_owner text, p_kind text, p_from uuid, p_to uuid)
RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT wrapt_foundation_v1._trusted(p_owner)
        OR EXISTS (SELECT 1 FROM graph.link_kind k WHERE k.kind = p_kind
            AND wrapt_foundation_v1._may(p_owner, 'module', k.owner_module))
        OR (wrapt_foundation_v1._may(p_owner, 'link_kind', p_kind) AND EXISTS (
            SELECT 1 FROM graph.entity e WHERE e.id IN (p_from, p_to)
                AND wrapt_foundation_v1._owns(p_owner, e.prefix, e.module)))
$$;

-- Locks both ends of a new link and checks that they are there and live and that the kind allows
-- them. `p_to_deleted`: the target may be in the bin (a column can point at a deleted record).
CREATE FUNCTION wrapt_foundation_v1._check_ends(
    p_kind text, p_from uuid, p_to uuid, p_to_deleted boolean
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    k record;
    e record;
    v_from text;
    v_to text;
    v_found integer := 0;
BEGIN
    SELECT x."symmetric" AS both_ways, x.allowed_from, x.allowed_to INTO k
    FROM graph.link_kind x WHERE x.kind = p_kind;
    IF NOT FOUND THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'unknown link kind');
    END IF;
    FOR e IN SELECT r.id, r.prefix, r.state FROM graph.entity r WHERE r.id IN (p_from, p_to)
        ORDER BY r.id FOR SHARE
    LOOP
        v_found := v_found + 1;
        IF e.state NOT IN ('active', 'archived')
            AND NOT (p_to_deleted AND e.id = p_to AND e.state = 'deleted') THEN
            PERFORM wrapt_foundation_v1._fail('WP409', format('record %s is %s', e.id, e.state));
        END IF;
        IF e.id = p_from THEN v_from := e.prefix; ELSE v_to := e.prefix; END IF;
    END LOOP;
    IF v_found <> 2 THEN
        PERFORM wrapt_foundation_v1._fail('WP404', 'there is no such record');
    END IF;
    IF NOT ((k.allowed_from IS NULL OR COALESCE(v_from = ANY (k.allowed_from), false))
            AND (k.allowed_to IS NULL OR COALESCE(v_to = ANY (k.allowed_to), false)))
        AND NOT (k.both_ways
            AND (k.allowed_from IS NULL OR COALESCE(v_to = ANY (k.allowed_from), false))
            AND (k.allowed_to IS NULL OR COALESCE(v_from = ANY (k.allowed_to), false))) THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'this link kind does not join these records');
    END IF;
END
$$;

-- Adds a link: {"from", "to", "kind", "source", "anchor", "anchor_key"}. "source" is 'user',
-- 'agent' or 'system'. Both ends are locked and must be live; whether the caller may see the other
-- end is decided before (`source_resolve`). A kind without a direction is stored one way round.
-- Returns the id, or NULL when the link is there already.
CREATE FUNCTION wrapt_foundation_v1.link_add(p_owner text, p_link jsonb, p_origin jsonb) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
    v_id uuid := wrapt_foundation_v1.next_id();
    v_swap uuid;
    d record;
BEGIN
    SELECT * INTO d FROM jsonb_to_record(p_link) AS x("from" uuid, "to" uuid, kind text, source text,
        anchor jsonb, anchor_key text);
    IF NOT wrapt_foundation_v1._may_link(v_owner, d.kind, d."from", d."to") THEN
        PERFORM wrapt_foundation_v1._refuse('make this link');
    ELSIF d.kind = 'mentions' OR d.source IS NULL OR d.source LIKE 'fk:%' OR d.source LIKE 'mention:%' THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'links of columns and texts have functions of their own');
    END IF;
    PERFORM wrapt_foundation_v1._check_ends(d.kind, d."from", d."to", false);
    IF d."from" > d."to" AND (SELECT k."symmetric" FROM graph.link_kind k WHERE k.kind = d.kind) THEN
        v_swap := d."from";
        d."from" := d."to";
        d."to" := v_swap;
    END IF;
    INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor, anchor_key, created_by, created_via)
    VALUES (v_id, d."from", d."to", d.kind, d.source, d.anchor, COALESCE(d.anchor_key, ''),
        (p_origin->>'user_id')::uuid, p_origin->'actor')
    ON CONFLICT DO NOTHING;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF v_loud THEN
        PERFORM wrapt_foundation_v1._link_event(p_origin, 'graph.link.created', v_id, d."from", d."to", d.kind, d.source);
    END IF;
    RETURN v_id;
END
$$;

-- Removes a link by its id and returns it; no row when it is gone already. Links of columns and
-- texts change only with them.
CREATE FUNCTION wrapt_foundation_v1.link_remove(p_owner text, p_id uuid, p_origin jsonb)
RETURNS TABLE (link_id uuid, from_id uuid, to_id uuid, kind text, source text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
BEGIN
    SELECT l.id, l.from_id, l.to_id, l.kind, l.source INTO link_id, from_id, to_id, kind, source
    FROM graph.link l WHERE l.id = p_id FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    IF NOT (wrapt_foundation_v1._may_link(v_owner, kind, from_id, to_id) OR EXISTS (
        SELECT 1 FROM graph.entity e WHERE e.id = from_id
            AND wrapt_foundation_v1._owns(v_owner, e.prefix, e.module))) THEN
        PERFORM wrapt_foundation_v1._refuse('remove this link');
    ELSIF source LIKE 'fk:%' OR source LIKE 'mention:%' THEN
        PERFORM wrapt_foundation_v1._fail('WP409', 'this link changes only with its column or text');
    END IF;
    DELETE FROM graph.link l WHERE l.id = p_id;
    IF v_loud THEN
        PERFORM wrapt_foundation_v1._link_event(p_origin, 'graph.link.deleted', link_id, from_id, to_id, kind, source);
    END IF;
    RETURN NEXT;
END
$$;

-- The same, for the link between two records. Returns its id, or NULL when there is none.
CREATE FUNCTION wrapt_foundation_v1.link_remove_between(
    p_owner text, p_from uuid, p_to uuid, p_kind text, p_source text, p_anchor_key text, p_origin jsonb
) RETURNS uuid
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT r.link_id FROM graph.link l
        CROSS JOIN LATERAL wrapt_foundation_v1.link_remove(p_owner, l.id, p_origin) r
    WHERE l.kind = p_kind AND l.source = p_source AND l.anchor_key = p_anchor_key
        AND ((l.from_id = p_from AND l.to_id = p_to)
            OR (l.from_id = p_to AND l.to_id = p_from
                AND EXISTS (SELECT 1 FROM graph.link_kind k WHERE k.kind = p_kind AND k."symmetric")))
$$;

-- Makes the link of a column follow it: at most one link of this kind and field starts at the own
-- record. `p_to` NULL clears it. Returns what changed: op 'deleted' or 'created'.
CREATE FUNCTION wrapt_foundation_v1.link_fk_set(
    p_owner text, p_from uuid, p_to uuid, p_kind text, p_field text, p_origin jsonb
) RETURNS TABLE (op text, link_id uuid, to_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
    v_source text := 'fk:' || p_field;
BEGIN
    IF p_field !~ '^[a-z][a-z0-9_.:-]{0,99}$' OR p_kind = 'mentions' THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'wrong field or kind');
    ELSIF EXISTS (SELECT 1 FROM graph.link_kind k WHERE k.kind = p_kind AND k."symmetric") THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'a column has a direction, this link kind has none');
    END IF;
    PERFORM wrapt_foundation_v1._own_for_update(v_owner, ARRAY[p_from], ARRAY['active', 'archived', 'deleted']);
    IF NOT wrapt_foundation_v1._may_link(v_owner, p_kind, p_from, p_to) THEN
        PERFORM wrapt_foundation_v1._refuse('make this link');
    END IF;
    IF p_to IS NOT NULL THEN
        PERFORM wrapt_foundation_v1._check_fk_target(p_kind, p_from, p_to);
    END IF;
    op := 'deleted';
    FOR link_id, to_id IN
        WITH gone AS (DELETE FROM graph.link l WHERE l.from_id = p_from AND l.kind = p_kind
            AND l.source = v_source AND (p_to IS NULL OR l.to_id <> p_to) RETURNING l.id, l.to_id)
        SELECT g.id, g.to_id FROM gone g ORDER BY g.id
    LOOP
        IF v_loud THEN
            PERFORM wrapt_foundation_v1._link_event(p_origin, 'graph.link.deleted', link_id, p_from, to_id, p_kind, v_source);
        END IF;
        RETURN NEXT;
    END LOOP;
    IF p_to IS NULL THEN
        RETURN;
    END IF;
    INSERT INTO graph.link AS l (id, from_id, to_id, kind, source, anchor_key, created_by, created_via)
    VALUES (wrapt_foundation_v1.next_id(), p_from, p_to, p_kind, v_source, '',
        (p_origin->>'user_id')::uuid, p_origin->'actor')
    ON CONFLICT DO NOTHING RETURNING l.id INTO link_id;
    IF link_id IS NOT NULL AND FOUND THEN
        op := 'created';
        to_id := p_to;
        IF v_loud THEN
            PERFORM wrapt_foundation_v1._link_event(p_origin, 'graph.link.created', link_id, p_from, p_to, p_kind, v_source);
        END IF;
        RETURN NEXT;
    END IF;
END
$$;

-- The target of a column: there, not merged or gone, and allowed by the kind.
CREATE FUNCTION wrapt_foundation_v1._check_fk_target(p_kind text, p_from uuid, p_to uuid) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_state text;
    v_ok boolean;
BEGIN
    SELECT t.state INTO v_state FROM graph.entity t WHERE t.id = p_to FOR SHARE;
    IF NOT FOUND THEN
        PERFORM wrapt_foundation_v1._fail('WP404', 'there is no such record');
    ELSIF v_state NOT IN ('active', 'archived', 'deleted') THEN
        PERFORM wrapt_foundation_v1._fail('WP409', format('record %s is %s', p_to, v_state));
    END IF;
    SELECT (k.allowed_from IS NULL OR COALESCE(f.prefix = ANY (k.allowed_from), false))
        AND (k.allowed_to IS NULL OR COALESCE(t.prefix = ANY (k.allowed_to), false)) INTO v_ok
    FROM graph.link_kind k, graph.entity f, graph.entity t
    WHERE k.kind = p_kind AND f.id = p_from AND t.id = p_to;
    IF v_ok IS NOT TRUE THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'this link kind does not join these records');
    END IF;
END
$$;

-- Writes what the text of a field mentions: `p_add` is a list of {"to", "anchor", "anchor_key"},
-- `p_remove` of {"id", "to"} (a link that moved meanwhile stays). The own record is locked first,
-- then the targets. Returns what changed: op 'created' or 'deleted'.
CREATE FUNCTION wrapt_foundation_v1.mention_set(
    p_owner text, p_from uuid, p_field text, p_add jsonb, p_remove jsonb, p_origin jsonb
) RETURNS TABLE (op text, link_id uuid, to_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
    v_source text := 'mention:' || p_field;
    v_targets uuid[] := ARRAY(SELECT DISTINCT (a.value->>'to')::uuid
        FROM jsonb_array_elements(p_add) a);
    v_live bigint;
    d record;
BEGIN
    IF p_field !~ '^[a-z][a-z0-9_.:-]{0,99}$' THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'wrong field');
    END IF;
    PERFORM wrapt_foundation_v1._own_for_update(v_owner, ARRAY[p_from], ARRAY['active', 'archived', 'deleted']);
    PERFORM 1 FROM graph.entity e WHERE e.id = ANY (v_targets) ORDER BY e.id FOR SHARE;
    SELECT count(*) INTO v_live FROM graph.entity e
    WHERE e.id = ANY (v_targets) AND e.state IN ('active', 'archived');
    IF v_live <> cardinality(v_targets) THEN
        PERFORM wrapt_foundation_v1._fail('WP409', 'a mentioned record is gone');
    END IF;
    FOR d IN SELECT x."to", x.anchor, x.anchor_key FROM ROWS FROM (jsonb_to_recordset(p_add)
        AS ("to" uuid, anchor jsonb, anchor_key text)) WITH ORDINALITY AS x ORDER BY x.ordinality
    LOOP
        INSERT INTO graph.link AS l (id, from_id, to_id, kind, source, anchor, anchor_key, created_by, created_via)
        VALUES (wrapt_foundation_v1.next_id(), p_from, d."to", 'mentions', v_source, d.anchor,
            COALESCE(d.anchor_key, ''), (p_origin->>'user_id')::uuid, p_origin->'actor')
        ON CONFLICT DO NOTHING RETURNING l.id INTO link_id;
        CONTINUE WHEN NOT FOUND;
        op := 'created';
        to_id := d."to";
        IF v_loud THEN
            PERFORM wrapt_foundation_v1._link_event(p_origin, 'graph.link.created', link_id, p_from, to_id, 'mentions', v_source);
        END IF;
        RETURN NEXT;
    END LOOP;
    FOR d IN SELECT x.id, x."to" FROM ROWS FROM (jsonb_to_recordset(p_remove)
        AS (id uuid, "to" uuid)) WITH ORDINALITY AS x ORDER BY x.ordinality
    LOOP
        DELETE FROM graph.link l WHERE l.id = d.id AND l.to_id = d."to" AND l.from_id = p_from
            AND l.source = v_source;
        CONTINUE WHEN NOT FOUND;
        op := 'deleted';
        link_id := d.id;
        to_id := d."to";
        IF v_loud THEN
            PERFORM wrapt_foundation_v1._link_event(p_origin, 'graph.link.deleted', link_id, p_from, to_id, 'mentions', v_source);
        END IF;
        RETURN NEXT;
    END LOOP;
END
$$;

-- Sets which people the text of a field mentions. Each new one gets the event
-- `graph.user.mentioned`. Returns what changed: op 'added' or 'removed'.
CREATE FUNCTION wrapt_foundation_v1.user_mention_set(
    p_owner text, p_id uuid, p_field text, p_users uuid[], p_origin jsonb
) RETURNS TABLE (op text, user_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
BEGIN
    IF p_field !~ '^[a-z][a-z0-9_.:-]{0,99}$' THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'wrong field');
    END IF;
    PERFORM wrapt_foundation_v1._own_for_update(v_owner, ARRAY[p_id], ARRAY['active', 'archived', 'deleted']);
    op := 'added';
    FOR user_id IN
        WITH fresh AS (
            INSERT INTO graph.user_mention AS m (entity_id, user_id, field)
            SELECT DISTINCT p_id, u, p_field FROM unnest(p_users) u
            ON CONFLICT DO NOTHING RETURNING m.user_id)
        SELECT f.user_id FROM fresh f ORDER BY f.user_id
    LOOP
        IF v_loud THEN
            PERFORM wrapt_foundation_v1._record_event(p_origin, 'graph.user.mentioned', p_id,
                jsonb_build_object('user_id', user_id, 'field', p_field));
        END IF;
        RETURN NEXT;
    END LOOP;
    op := 'removed';
    RETURN QUERY
        WITH gone AS (DELETE FROM graph.user_mention m WHERE m.entity_id = p_id AND m.field = p_field
            AND NOT m.user_id = ANY (p_users) RETURNING m.user_id)
        SELECT op, g.user_id FROM gone g ORDER BY g.user_id;
END
$$;

-- ---- merging ---------------------------------------------------------------------------------

-- Deletes links and writes their events; returns them as the record of a merge keeps them.
CREATE FUNCTION wrapt_foundation_v1._drop_links(p_ids uuid[], p_loud boolean, p_origin jsonb)
RETURNS jsonb
LANGUAGE plpgsql AS $$
DECLARE
    v_links jsonb := '[]';
    l record;
BEGIN
    FOR l IN WITH gone AS (DELETE FROM graph.link k WHERE k.id = ANY (p_ids) RETURNING k.*)
        SELECT * FROM gone g ORDER BY g.id
    LOOP
        v_links := v_links || jsonb_build_array(jsonb_build_object('id', l.id, 'from_id', l.from_id,
            'to_id', l.to_id, 'kind', l.kind, 'source', l.source, 'anchor', l.anchor,
            'anchor_key', l.anchor_key, 'created_by', l.created_by, 'created_via', l.created_via,
            'created_at', wrapt_foundation_v1._instant(l.created_at)));
        IF p_loud THEN
            PERFORM wrapt_foundation_v1._link_event(p_origin, 'graph.link.deleted', l.id, l.from_id, l.to_id, l.kind, l.source);
        END IF;
    END LOOP;
    RETURN v_links;
END
$$;

-- A digest of everything in the record of a merge that an undo moves or brings back, by name and
-- type: the way a moment is written, the order of the keys and what else the record tells do not
-- count. The state, the title and the mentions of people are not in it: they stay on the loser,
-- where its owner may set them anyway.
CREATE FUNCTION wrapt_foundation_v1._merge_changes(p_trail jsonb) RETURNS bytea
LANGUAGE sql STABLE AS $$
    SELECT sha256(convert_to(jsonb_build_object(
        'repointed', (SELECT jsonb_agg(to_jsonb(x) ORDER BY x.id)
            FROM jsonb_to_recordset(p_trail->'repointed')
                AS x(id uuid, from_before uuid, to_before uuid, from_after uuid, to_after uuid)),
        'removed_links', (SELECT jsonb_agg(to_jsonb(x) || jsonb_build_object(
                'created_at', wrapt_foundation_v1._instant(x.created_at)) ORDER BY x.id)
            FROM jsonb_to_recordset(p_trail->'removed_links')
                AS x(id uuid, from_id uuid, to_id uuid, kind text, source text, anchor jsonb,
                    anchor_key text, created_by uuid, created_via jsonb, created_at timestamptz)),
        'moved_aliases', p_trail->'moved_aliases', 'merged_alias', p_trail->'merged_alias',
        'redirected', p_trail->'redirected')::text, 'UTF8'))
$$;

-- Merges one own record into another of the same type: links, mentions and aliases move, the loser
-- stays as a marker that points at the winner. Returns what changed, for `entity_unmerge`:
-- {"loser_state", "loser_title", "loser_chip_state", "repointed", "removed_links",
-- "moved_aliases", "merged_alias", "redirected", "user_mentions", "derived"}; "derived" counts the
-- removed links that came from the loser's own columns and texts. The caller keeps it as it is.
CREATE FUNCTION wrapt_foundation_v1.entity_merge(
    p_owner text, p_loser uuid, p_winner uuid, p_origin jsonb
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
    l record;
    w record;
    m record;
    v_derived jsonb;
    v_dropped jsonb;
    v_repointed jsonb;
    v_mentions jsonb := '[]';
    v_aliases jsonb;
    v_redirected jsonb;
    v_trail jsonb;
BEGIN
    IF p_loser = p_winner THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'a record cannot be merged into itself');
    END IF;
    PERFORM wrapt_foundation_v1.entity_hold(p_owner, ARRAY[p_loser, p_winner], ARRAY[p_loser]);
    PERFORM wrapt_foundation_v1._own_for_update(v_owner, ARRAY[p_loser, p_winner], ARRAY['active', 'archived', 'deleted']);
    SELECT * INTO l FROM graph.entity e WHERE e.id = p_loser;
    SELECT * INTO w FROM graph.entity e WHERE e.id = p_winner;
    IF w.state = 'deleted' THEN
        PERFORM wrapt_foundation_v1._fail('WP409', format('record %s is deleted', p_winner));
    ELSIF l.entity_type <> w.entity_type THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'only records of one type can be merged');
    ELSIF EXISTS (SELECT 1 FROM graph.entity e WHERE e.parent_id = p_loser) THEN
        PERFORM wrapt_foundation_v1._fail('WP409', format('record %s has parts', p_loser));
    END IF;

    -- What the loser's own columns and text link to goes with them.
    v_derived := wrapt_foundation_v1._drop_links(ARRAY(SELECT k.id FROM graph.link k
        WHERE k.from_id = p_loser AND (k.source LIKE 'fk:%' OR k.source LIKE 'mention:%')), v_loud, p_origin);

    -- A link that would point at itself, or that the winner has already, goes too.
    v_dropped := wrapt_foundation_v1._drop_links(ARRAY(
        WITH moved AS (
            SELECT k.id, k.kind, k.source, k.anchor_key, d."symmetric" AS sym,
                CASE WHEN k.from_id = p_loser THEN p_winner ELSE k.from_id END AS f,
                CASE WHEN k.to_id = p_loser THEN p_winner ELSE k.to_id END AS t
            FROM graph.link k JOIN graph.link_kind d ON d.kind = k.kind
            WHERE k.from_id = p_loser OR k.to_id = p_loser
        ), oriented AS (
            SELECT o.id, o.kind, o.source, o.anchor_key, CASE WHEN o.sym AND o.f > o.t THEN o.t ELSE o.f END AS nf,
                CASE WHEN o.sym AND o.f > o.t THEN o.f ELSE o.t END AS nt FROM moved o
        )
        SELECT o.id FROM oriented o WHERE o.nf = o.nt OR EXISTS (
            SELECT 1 FROM graph.link x WHERE x.from_id = o.nf AND x.to_id = o.nt AND x.kind = o.kind
                AND x.source = o.source AND x.anchor_key = o.anchor_key AND x.id <> o.id)), v_loud, p_origin);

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

    FOR m IN DELETE FROM graph.user_mention u WHERE u.entity_id = p_loser
        RETURNING u.user_id, u.field, u.created_at
    LOOP
        INSERT INTO graph.user_mention (entity_id, user_id, field, created_at)
        VALUES (p_winner, m.user_id, m.field, m.created_at) ON CONFLICT DO NOTHING;
        v_mentions := v_mentions || jsonb_build_array(jsonb_build_object('user_id', m.user_id,
            'field', m.field, 'created_at', wrapt_foundation_v1._instant(m.created_at), 'copied', FOUND));
    END LOOP;
    WITH moved AS (UPDATE graph.alias a SET entity_id = p_winner WHERE a.entity_id = p_loser RETURNING a.alias)
    SELECT COALESCE(jsonb_agg(a.alias ORDER BY a.alias), '[]') INTO v_aliases FROM moved a;
    IF l.number IS NOT NULL THEN
        INSERT INTO graph.alias (alias, entity_id, reason)
        VALUES (l.prefix || '-' || l.number, p_winner, 'merged');
    END IF;
    WITH moved AS (UPDATE graph.entity e SET merged_into = p_winner, updated_at = now()
        WHERE e.merged_into = p_loser RETURNING e.id)
    SELECT COALESCE(jsonb_agg(e.id ORDER BY e.id), '[]') INTO v_redirected FROM moved e;
    UPDATE graph.entity e SET state = 'merged', merged_into = p_winner, title = '', chip_state = NULL,
        updated_at = now() WHERE e.id = p_loser;
    IF v_loud THEN
        PERFORM wrapt_foundation_v1._pair_event(p_origin, 'graph.entity.merged', p_loser, p_winner);
    END IF;
    v_trail := jsonb_build_object('loser_state', l.state, 'loser_title', l.title,
        'loser_chip_state', l.chip_state, 'repointed', v_repointed,
        'removed_links', v_derived || v_dropped, 'moved_aliases', v_aliases,
        'merged_alias', l.prefix || '-' || l.number, 'redirected', v_redirected,
        'user_mentions', v_mentions, 'derived', jsonb_array_length(v_derived));
    INSERT INTO wrapt_foundation_v1.merged AS m (loser, winner, changes)
    VALUES (p_loser, p_winner, wrapt_foundation_v1._merge_changes(v_trail))
    ON CONFLICT (loser) DO UPDATE SET winner = EXCLUDED.winner, changes = EXCLUDED.changes;
    RETURN v_trail;
END
$$;

-- Undoes a merge from what `entity_merge` returned, until `p_undo_until`. 'WP422' when that is not
-- what this merge changed; 'WP409' when no such merge is on record: it was undone, or it is from
-- before Wrapt kept a record, which only the server itself may undo. A link that changed since
-- stays as it is. Returns {"restored_links", "recreated_links", "kept_links", "kept_deleted",
-- "aliases", "merged_alias_removed"}.
CREATE FUNCTION wrapt_foundation_v1.entity_unmerge(
    p_owner text, p_loser uuid, p_winner uuid, p_trail jsonb, p_undo_until timestamptz, p_origin jsonb
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_owner text := wrapt_foundation_v1._enter(p_owner);
    v_loud boolean := wrapt_foundation_v1._loud(p_origin);
    v_state text := p_trail->>'loser_state';
    v_restored uuid[] := '{}';
    v_recreated uuid[] := '{}';
    v_kept uuid[] := '{}';
    v_deleted uuid[] := '{}';
    v_aliases text[];
    v_alias_removed boolean := false;
    v_merge record;
    r record;
BEGIN
    IF p_loser = p_winner OR v_state IS NULL OR v_state NOT IN ('active', 'archived', 'deleted') THEN
        PERFORM wrapt_foundation_v1._fail('WP422', 'this is not the record of a merge');
    ELSIF now() > p_undo_until THEN
        PERFORM wrapt_foundation_v1._fail('WP409', 'the time to undo this merge is over');
    END IF;
    PERFORM wrapt_foundation_v1.entity_hold(p_owner, ARRAY[p_loser, p_winner], ARRAY[p_winner]);
    PERFORM wrapt_foundation_v1._own_for_update(v_owner, ARRAY[p_loser], ARRAY['merged']);
    PERFORM wrapt_foundation_v1._own_for_update(v_owner, ARRAY[p_winner], ARRAY['active', 'archived']);
    UPDATE graph.entity e SET state = v_state, title = p_trail->>'loser_title',
        chip_state = p_trail->>'loser_chip_state', merged_into = NULL, updated_at = now()
    WHERE e.id = p_loser AND e.merged_into = p_winner;
    IF NOT FOUND THEN
        PERFORM wrapt_foundation_v1._fail('WP409', format('%s is not merged into %s', p_loser, p_winner));
    END IF;
    DELETE FROM wrapt_foundation_v1.merged x WHERE x.loser = p_loser RETURNING x.* INTO v_merge;
    IF FOUND THEN
        IF v_merge.winner <> p_winner
            OR v_merge.changes <> wrapt_foundation_v1._merge_changes(p_trail) THEN
            PERFORM wrapt_foundation_v1._fail('WP422', 'this is not the record of this merge');
        END IF;
    ELSIF NOT wrapt_foundation_v1._trusted(wrapt_foundation_v1.session_owner()) THEN
        PERFORM wrapt_foundation_v1._fail('WP409', 'there is no record of this merge');
    END IF;
    IF p_trail->>'merged_alias' IS NOT NULL THEN
        DELETE FROM graph.alias a WHERE a.alias = p_trail->>'merged_alias' AND a.entity_id = p_winner
            AND a.reason = 'merged';
        v_alias_removed := FOUND;
    END IF;
    WITH moved AS (UPDATE graph.alias a SET entity_id = p_loser
        WHERE a.alias = ANY (wrapt_foundation_v1._texts(p_trail->'moved_aliases')) AND a.entity_id = p_winner
        RETURNING a.alias)
    SELECT COALESCE(array_agg(m.alias ORDER BY m.alias), '{}') INTO v_aliases FROM moved m;
    UPDATE graph.entity e SET merged_into = p_loser, updated_at = now()
    WHERE e.id = ANY (wrapt_foundation_v1._texts(p_trail->'redirected')::uuid[]) AND e.merged_into = p_winner;

    -- Links that were repointed move back while they are as the merge left them.
    FOR r IN SELECT * FROM jsonb_to_recordset(COALESCE(p_trail->'repointed', '[]'))
        AS x(id uuid, from_before uuid, to_before uuid, from_after uuid, to_after uuid)
    LOOP
        UPDATE graph.link l SET from_id = r.from_before, to_id = r.to_before
        WHERE l.id = r.id AND l.from_id = r.from_after AND l.to_id = r.to_after
            AND r.from_before <> r.to_before AND NOT EXISTS (SELECT 1 FROM graph.link x
                WHERE x.from_id = r.from_before AND x.to_id = r.to_before AND x.kind = l.kind
                    AND x.source = l.source AND x.anchor_key = l.anchor_key AND x.id <> l.id);
        IF FOUND THEN
            v_restored := v_restored || r.id;
        ELSE
            v_kept := v_kept || r.id;
            IF NOT EXISTS (SELECT 1 FROM graph.link l WHERE l.id = r.id) THEN
                v_deleted := v_deleted || r.id;
            END IF;
        END IF;
    END LOOP;

    -- Links that the merge removed come back unless their id or place is taken.
    FOR r IN SELECT * FROM jsonb_to_recordset(COALESCE(p_trail->'removed_links', '[]'))
        AS x(id uuid, from_id uuid, to_id uuid, kind text, source text, anchor jsonb, anchor_key text,
            created_by uuid, created_via jsonb, created_at timestamptz)
    LOOP
        INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor, anchor_key, created_by,
            created_via, created_at)
        VALUES (r.id, r.from_id, r.to_id, r.kind, r.source, r.anchor, r.anchor_key, r.created_by,
            r.created_via, r.created_at)
        ON CONFLICT DO NOTHING;
        IF FOUND THEN
            v_recreated := v_recreated || r.id;
            IF v_loud THEN
                PERFORM wrapt_foundation_v1._link_event(p_origin, 'graph.link.created', r.id, r.from_id, r.to_id, r.kind, r.source);
            END IF;
        ELSE
            v_kept := v_kept || r.id;
        END IF;
    END LOOP;

    -- Only the copies that the merge made leave the winner.
    DELETE FROM graph.user_mention u
    USING jsonb_to_recordset(COALESCE(p_trail->'user_mentions', '[]')) AS x(user_id uuid, field text, copied boolean)
    WHERE x.copied AND u.entity_id = p_winner AND u.user_id = x.user_id AND u.field = x.field;
    INSERT INTO graph.user_mention (entity_id, user_id, field, created_at)
    SELECT p_loser, x.user_id, x.field, x.created_at
    FROM jsonb_to_recordset(COALESCE(p_trail->'user_mentions', '[]')) AS x(user_id uuid, field text, created_at timestamptz)
    ON CONFLICT DO NOTHING;
    IF v_loud THEN
        PERFORM wrapt_foundation_v1._pair_event(p_origin, 'graph.entity.unmerged', p_loser, p_winner);
    END IF;
    RETURN jsonb_build_object('restored_links', to_jsonb(v_restored), 'recreated_links', to_jsonb(v_recreated),
        'kept_links', to_jsonb(v_kept), 'kept_deleted', to_jsonb(v_deleted), 'aliases', to_jsonb(v_aliases),
        'merged_alias_removed', v_alias_removed);
END
$$;
