-- The Directory's write functions for other plugins, part 3: what a plugin adds to a record
-- (identifiers of its own kinds and fields), what its creation sources said, the undo of a
-- merge, and who may call what.
--
-- What a plugin may add stands in its manifest. For a plugin inside the server the server checks a
-- value's form and passes on what the manifest says about its kind. For a plugin with a login of its
-- own only `directory.declaration` counts, which Wrapt writes when it installs the plugin. In both
-- cases the functions keep the plugin inside its own names: a kind or a field starts with its id.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The identifier kinds and fields of the plugins that have a login of their own, as Wrapt accepted
-- them. `compares`: the plugin may page through all records of the type to find its own among them.
CREATE TABLE directory.declaration (
    plugin_id text NOT NULL,
    what text NOT NULL CHECK (what IN ('identifier', 'field')),
    name text NOT NULL CHECK (char_length(name) BETWEEN 3 AND 200),
    entity text NOT NULL CHECK (entity IN ('person', 'organization', 'account')),
    data_class text,
    compares boolean NOT NULL DEFAULT false,
    PRIMARY KEY (what, name),
    CONSTRAINT declaration_own_name CHECK (starts_with(name, plugin_id || '.'))
);

-- An unexpected error of a call that takes back its own rows, so that the caller's transaction
-- can go on: an error that another try may not meet, or a code.
CREATE FUNCTION directory_api_v1._caught(p_state text, p_detail text) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN p_state IN ('40001', '40P01') THEN directory_api_v1._error('transient', p_state)
        WHEN p_state = 'WD001' THEN directory_api_v1._error('internal', p_detail)
        WHEN p_state IN ('23505', 'WP409') THEN directory_api_v1._error('internal', 'conflict')
        ELSE directory_api_v1._error('internal', 'internal') END
$$;

-- Whether a kind or a field is one of the plugin's own.
CREATE FUNCTION directory_api_v1._own(p_who directory_api_v1.writer, p_name text) RETURNS boolean
LANGUAGE sql IMMUTABLE AS $$
    SELECT strpos(p_name, '.') > 1 AND split_part(p_name, '.', 1) = p_who.source
$$;

-- ---- what a plugin declared ----------------------------------------------------------------

-- Replaces what a plugin with a login of its own may add to records, with a list from its manifest:
-- {"what": "identifier" or "field", "name", "entity", "data_class", "compares"}. An empty list
-- takes everything away. For the core when it installs or removes the plugin, after it has accepted
-- the manifest; nobody else may call it.
CREATE FUNCTION directory_api_v1._declare(p_plugin text, p_declared jsonb) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM jsonb_array_elements(p_declared) d
        WHERE NOT directory_api_v1._class_fits(p_plugin, d->>'data_class')) THEN
        RAISE EXCEPTION 'directory: a declared data class is not one of Wrapt or of the plugin'
            USING ERRCODE = 'check_violation';
    END IF;
    DELETE FROM directory.declaration WHERE plugin_id = p_plugin;
    INSERT INTO directory.declaration (plugin_id, what, name, entity, data_class, compares)
    SELECT p_plugin, d.what, d.name, d.entity, d.data_class, COALESCE(d.compares, false)
    FROM jsonb_to_recordset(p_declared)
        AS d(what text, name text, entity text, data_class text, compares boolean);
END
$$;

-- The kinds of a plugin with a login of its own, as `place_identifiers` takes them.
CREATE FUNCTION directory_api_v1._declared_kinds(p_plugin text) RETURNS jsonb
LANGUAGE sql STABLE AS $$
    SELECT COALESCE(jsonb_object_agg(d.name, jsonb_build_object('entity', d.entity,
        'data_class', d.data_class, 'refusal', 'a value of ' || to_jsonb(d.name)::text || ' does not fit')), '{}')
    FROM directory.declaration d WHERE d.plugin_id = p_plugin AND d.what = 'identifier'
$$;

-- The fields of a plugin with a login of its own, as `write_attributes` takes them. Of what the
-- caller says only its refusal counts.
CREATE FUNCTION directory_api_v1._declared_fields(p_plugin text, p_values jsonb, p_said jsonb)
RETURNS jsonb
LANGUAGE sql STABLE AS $$
    SELECT jsonb_object_agg(e.entity, jsonb_build_object(
        'classes', (SELECT COALESCE(jsonb_object_agg(d.name, d.data_class), '{}')
            FROM directory.declaration d
            WHERE d.plugin_id = p_plugin AND d.what = 'field' AND d.entity = e.entity),
        'refusal', CASE WHEN EXISTS (SELECT 1 FROM jsonb_object_keys(p_values) k WHERE NOT EXISTS (
                SELECT 1 FROM directory.declaration d WHERE d.plugin_id = p_plugin
                  AND d.what = 'field' AND d.entity = e.entity AND d.name = k))
            THEN 'the plugin does not add such a field to this type of record'
            ELSE p_said->e.entity->>'refusal' END))
    FROM (VALUES ('person'), ('organization'), ('account')) e(entity)
$$;

-- ---- what a plugin adds to a record --------------------------------------------------------

-- The project of an account: its own, or that of the organization it is billed as.
CREATE FUNCTION directory_api_v1._account_project(p_id uuid, p_own uuid) RETURNS uuid
LANGUAGE sql STABLE AS $$
    SELECT COALESCE(p_own, (SELECT r.project_id FROM directory.relation r
        WHERE r.to_id = p_id AND r.kind = 'billed_as' AND r.valid_to IS NULL
        ORDER BY r.valid_from DESC, r.id LIMIT 1))
$$;

-- Follows merges from `p_id` to the record that stands for it now, and holds that row, so that no
-- merge and no erasure passes it by. The id is null when there is no such record; `p_open` is
-- false when it was erased or trashed.
CREATE FUNCTION directory_api_v1._standing(
    p_table text, INOUT p_id uuid, OUT p_project uuid, OUT p_open boolean
)
LANGUAGE plpgsql AS $$
DECLARE
    v_status text;
    v_next uuid;
BEGIN
    FOR v_round IN 1..16 LOOP
        IF p_table = 'person' THEN
            SELECT project_id, status, merged_into INTO p_project, v_status, v_next
            FROM directory.person WHERE id = p_id FOR SHARE;
        ELSIF p_table = 'organization' THEN
            SELECT project_id, status, merged_into INTO p_project, v_status, v_next
            FROM directory.organization WHERE id = p_id FOR SHARE;
        ELSE
            SELECT directory_api_v1._account_project(a.id, a.project_id), 'active', NULL
            INTO p_project, v_status, v_next FROM directory.account a WHERE a.id = p_id FOR SHARE;
        END IF;
        EXIT WHEN NOT FOUND;
        IF v_next IS NULL THEN
            p_open := v_status IN ('active', 'hidden');
            RETURN;
        END IF;
        p_id := v_next;
    END LOOP;
    p_id := NULL;
    p_project := NULL;
    p_open := false;
END
$$;

-- Takes a plugin off the record's sources once it states nothing about it any more. The record
-- stays, also with no source left: nothing is deleted for the end of a statement.
CREATE FUNCTION directory_api_v1._drop_source(p_id uuid, p_source text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM directory_api_v1._touch(p_id);
    IF EXISTS (SELECT 1 FROM directory.identifier i
            JOIN directory.identifier_assertion a ON a.identifier_id = i.id
            WHERE i.entity_id = p_id AND i.valid_to IS NULL AND a.source_plugin = p_source
              AND a.valid_to IS NULL)
        OR EXISTS (SELECT 1 FROM directory.relation r
            JOIN directory.relation_assertion a ON a.relation_id = r.id
            WHERE (r.from_id = p_id OR r.to_id = p_id) AND r.valid_to IS NULL
              AND a.source_plugin = p_source AND a.valid_to IS NULL)
        OR EXISTS (SELECT 1 FROM directory.attribute x
            WHERE x.entity_id = p_id AND x.source_plugin = p_source AND x.valid_to IS NULL) THEN
        RETURN;
    END IF;
    UPDATE directory.person SET sources = array_remove(sources, p_source)
    WHERE id = p_id AND p_source = ANY(sources);
    UPDATE directory.organization SET sources = array_remove(sources, p_source)
    WHERE id = p_id AND p_source = ANY(sources);
    UPDATE directory.account SET sources = array_remove(sources, p_source)
    WHERE id = p_id AND p_source = ANY(sources);
END
$$;

-- `directory.identifier.asserted` or `directory.identifier.retracted`.
CREATE FUNCTION directory_api_v1._push_identifier(
    p_who directory_api_v1.writer, p_event text, p_entity uuid, p_payload jsonb
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_about directory_api_v1.about;
BEGIN
    IF p_who.emit THEN
        v_about := directory_api_v1._about(p_entity);
        PERFORM directory_api_v1._push(p_who, p_event, v_about,
            p_payload || jsonb_build_object('entity_id', p_entity, 'entity_ref', v_about.reference),
            p_entity);
    END IF;
END
$$;

-- Ends the plugin's own identifier `p_row`; it stays as history.
CREATE FUNCTION directory_api_v1._close_own(
    p_who directory_api_v1.writer, p_row uuid, p_entity uuid, p_kind text
) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE directory.identifier_assertion SET valid_to = now()
    WHERE identifier_id = p_row AND source_plugin = p_who.source AND valid_to IS NULL;
    UPDATE directory.identifier SET valid_to = now() WHERE id = p_row;
    PERFORM directory_api_v1._push_identifier(p_who, 'directory.identifier.retracted', p_entity,
        jsonb_build_object('identifier_id', p_row, 'kind', p_kind, 'closed', true));
    PERFORM directory_api_v1._drop_source(p_entity, p_who.source);
END
$$;

-- Moves one value of the plugin's own kind (`PlaceIdentifier`) from a record to another, or off
-- it. A value moves to the record the plugin names: only the plugin writes its kinds, so there is
-- nobody to conflict with. Returns whether something moved.
CREATE FUNCTION directory_api_v1._place_one(p_who directory_api_v1.writer, p_item jsonb, p_kind jsonb)
RETURNS boolean
LANGUAGE plpgsql AS $$
DECLARE
    v_kind text := p_item->>'kind';
    v_value text := p_item->>'value';
    v_class text := p_kind->>'data_class';
    v_confidence real := (p_item->>'confidence')::real;
    t record;
    f record;
    v_to uuid;
    v_project uuid;
    v_row uuid;
    v_entity uuid;
    v_changed boolean := false;
BEGIN
    IF p_item->>'to' IS NOT NULL THEN
        SELECT * INTO t FROM directory_api_v1._standing(p_kind->>'entity', (p_item->>'to')::uuid);
        IF t.p_open THEN
            v_to := t.p_id;
            v_project := t.p_project;
        END IF;
    END IF;
    IF p_item->>'from' IS NOT NULL THEN
        SELECT * INTO f FROM directory_api_v1._standing(p_kind->>'entity', (p_item->>'from')::uuid);
        IF f.p_id IS DISTINCT FROM v_to THEN
            SELECT id INTO v_row FROM directory.identifier
            WHERE entity_id = f.p_id AND kind = v_kind AND value_norm = v_value AND valid_to IS NULL
            FOR UPDATE;
            IF FOUND THEN
                PERFORM directory_api_v1._close_own(p_who, v_row, f.p_id, v_kind);
                v_changed := true;
            END IF;
        END IF;
    END IF;
    -- An account that belongs to nobody has no project, and an identifier needs one.
    IF v_to IS NULL OR v_project IS NULL THEN
        RETURN v_changed;
    END IF;
    -- Another transaction may add the same value at the same moment: the insert then waits for it
    -- and adds nothing, and the next round finds its row.
    FOR v_round IN 1..3 LOOP
        SELECT id, entity_id INTO v_row, v_entity FROM directory.identifier
        WHERE project_id = v_project AND kind = v_kind AND value_norm = v_value AND valid_to IS NULL
        FOR UPDATE;
        IF FOUND AND v_entity = v_to THEN
            -- Another statement about the same record: the old one ends and a new one starts, so
            -- that the undo of a merge sees a later change.
            IF NOT EXISTS (SELECT 1 FROM directory.identifier_assertion
                WHERE identifier_id = v_row AND source_plugin = p_who.source AND valid_to IS NULL
                  AND (method, confidence, data_class)
                      IS NOT DISTINCT FROM (p_item->>'method', v_confidence, v_class)) THEN
                UPDATE directory.identifier_assertion SET valid_to = now()
                WHERE identifier_id = v_row AND source_plugin = p_who.source AND valid_to IS NULL;
                PERFORM directory_api_v1._support_identifier(p_who, v_row, v_project,
                    p_item->>'method', v_confidence, '{}', v_class);
                PERFORM directory_api_v1._push_identifier(p_who, 'directory.identifier.asserted', v_to,
                    jsonb_build_object('identifier_id', v_row, 'kind', v_kind,
                        'method', p_item->>'method', 'outcome', 'supported'));
            END IF;
            RETURN v_changed;
        ELSIF FOUND THEN
            PERFORM directory_api_v1._close_own(p_who, v_row, v_entity, v_kind);
        END IF;
        v_row := wrapt_foundation_v1.next_id();
        INSERT INTO directory.identifier (id, project_id, kind, value_norm, entity_id, is_primary)
        VALUES (v_row, v_project, v_kind, v_value, v_to, false)
        ON CONFLICT (project_id, kind, value_norm) WHERE valid_to IS NULL DO NOTHING;
        IF FOUND THEN
            PERFORM directory_api_v1._support_identifier(p_who, v_row, v_project,
                p_item->>'method', v_confidence, '{}', v_class);
            PERFORM directory_api_v1._push_identifier(p_who, 'directory.identifier.asserted', v_to,
                jsonb_build_object('identifier_id', v_row, 'kind', v_kind,
                    'method', p_item->>'method', 'outcome', 'added'));
            PERFORM directory_api_v1._add_source(p_who, v_to);
            RETURN true;
        END IF;
    END LOOP;
    RAISE EXCEPTION 'directory: the value moves in another transaction' USING ERRCODE = '40001';
END
$$;

-- Places a list of values of the plugin's own kinds (`PlaceIdentifier`, each with `fits`: whether
-- the value has the form its kind asks for). `p_kinds` has for each declared kind its `entity`,
-- its `data_class` and the `refusal` for a value that does not fit. Returns how many moved. A
-- refused value writes nothing of its list.
CREATE FUNCTION directory_api_v1.place_identifiers(p_cx jsonb, p_items jsonb, p_kinds jsonb)
RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_item jsonb;
    v_kind jsonb;
    v_changes jsonb := '[]';
    v_moved bigint := 0;
    v_state text;
    v_detail text;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF NOT directory_api_v1._from_server() THEN
        p_kinds := directory_api_v1._declared_kinds(v_who.source);
    END IF;
    FOR v_item IN SELECT v FROM jsonb_array_elements(p_items) v LOOP
        v_kind := p_kinds->(v_item->>'kind');
        IF v_kind IS NULL OR NOT directory_api_v1._own(v_who, v_item->>'kind') THEN
            RETURN directory_api_v1._error('invalid',
                'the plugin did not declare the identifier ' || (v_item->'kind')::text);
        END IF;
        -- A list that finds everything in place writes nothing.
        CONTINUE WHEN EXISTS (SELECT 1 FROM directory.identifier i
            JOIN directory.identifier_assertion a
              ON a.identifier_id = i.id AND a.source_plugin = v_who.source AND a.valid_to IS NULL
            WHERE i.valid_to IS NULL AND i.kind = v_item->>'kind' AND i.value_norm = v_item->>'value'
              AND i.entity_id = (v_item->>'to')::uuid
              AND COALESCE((v_item->>'from')::uuid, i.entity_id) = i.entity_id
              AND (a.method, a.confidence, a.data_class) IS NOT DISTINCT FROM
                (v_item->>'method', (v_item->>'confidence')::real, v_kind->>'data_class'));
        IF NOT (v_item->>'fits')::boolean OR char_length(v_item->>'value') NOT BETWEEN 1 AND 500 THEN
            RETURN directory_api_v1._error('invalid', v_kind->>'refusal');
        END IF;
        v_changes := v_changes || v_item;
    END LOOP;
    BEGIN
        FOR v_item IN SELECT v FROM jsonb_array_elements(v_changes) v LOOP
            IF directory_api_v1._place_one(v_who, v_item, p_kinds->(v_item->>'kind')) THEN
                v_moved := v_moved + 1;
            END IF;
        END LOOP;
        PERFORM directory_api_v1._settle(v_who);
    EXCEPTION WHEN OTHERS THEN
        GET STACKED DIAGNOSTICS v_state = RETURNED_SQLSTATE, v_detail = PG_EXCEPTION_DETAIL;
        RETURN directory_api_v1._caught(v_state, v_detail);
    END;
    RETURN directory_api_v1._ok(to_jsonb(v_moved));
END
$$;

-- Deletes values of one of the plugin's own kinds, with their history.
CREATE FUNCTION directory_api_v1.forget_identifiers(p_cx jsonb, p_kind text, p_values text[])
RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_gone jsonb;
    v_row jsonb;
    v_state text;
    v_detail text;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF NOT directory_api_v1._own(v_who, p_kind) THEN
        RETURN directory_api_v1._error('invalid',
            'the plugin did not declare the identifier ' || to_jsonb(p_kind)::text);
    END IF;
    BEGIN
        WITH gone AS (DELETE FROM directory.identifier WHERE kind = p_kind AND value_norm = ANY(p_values)
            RETURNING id, entity_id, valid_to IS NULL AS was_current)
        SELECT COALESCE(jsonb_agg(to_jsonb(g) ORDER BY g.id), '[]') INTO v_gone FROM gone g
        WHERE g.was_current;
        FOR v_row IN SELECT v FROM jsonb_array_elements(v_gone) v LOOP
            PERFORM directory_api_v1._push_identifier(v_who, 'directory.identifier.retracted',
                (v_row->>'entity_id')::uuid,
                jsonb_build_object('identifier_id', v_row->'id', 'kind', p_kind, 'closed', true));
            PERFORM directory_api_v1._drop_source((v_row->>'entity_id')::uuid, v_who.source);
        END LOOP;
        PERFORM directory_api_v1._settle(v_who);
    EXCEPTION WHEN OTHERS THEN
        GET STACKED DIAGNOSTICS v_state = RETURNED_SQLSTATE, v_detail = PG_EXCEPTION_DETAIL;
        RETURN directory_api_v1._caught(v_state, v_detail);
    END;
    RETURN directory_api_v1._ok(NULL);
END
$$;

-- A page of the records that can have an identifier of the plugin's own kind (`IdentifiedEntity`),
-- with what the plugin finds its own among them by: the addresses of a person, or the key of an
-- account. A plugin with a login of its own needs Wrapt's leave to compare (`compares`), because
-- this lists every record of the type, also those its users may not open.
CREATE FUNCTION directory_api_v1.identified_after(
    p_cx jsonb, p_kind text, p_entity text, p_after uuid, p_limit bigint
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF NOT directory_api_v1._own(v_who, p_kind) THEN
        RETURN directory_api_v1._error('invalid',
            'the plugin did not declare the identifier ' || to_jsonb(p_kind)::text);
    END IF;
    IF NOT directory_api_v1._from_server() THEN
        SELECT d.entity INTO p_entity FROM directory.declaration d
        WHERE d.plugin_id = v_who.source AND d.what = 'identifier' AND d.name = p_kind AND d.compares;
        IF NOT FOUND THEN
            RETURN directory_api_v1._error('invalid',
                'the plugin may not list all records for the identifier ' || to_jsonb(p_kind)::text);
        END IF;
    END IF;
    RETURN directory_api_v1._ok((
        SELECT COALESCE(jsonb_agg(jsonb_build_object('id', e.id, 'project', e.project,
            'external_key', e.key,
            'emails', ARRAY(SELECT i.value_norm FROM directory.identifier i WHERE i.entity_id = e.id
                AND p_entity = 'person' AND i.kind = 'email' AND i.valid_to IS NULL ORDER BY i.value_norm),
            'values', ARRAY(SELECT i.value_norm FROM directory.identifier i WHERE i.entity_id = e.id
                AND i.kind = p_kind AND i.valid_to IS NULL ORDER BY i.value_norm)) ORDER BY e.id), '[]')
        FROM (SELECT x.id, x.project, x.key FROM (
                SELECT id, project_id, NULL::text FROM directory.person
                WHERE p_entity = 'person' AND status IN ('active', 'hidden')
                UNION ALL
                SELECT id, project_id, NULL FROM directory.organization
                WHERE p_entity = 'organization' AND status IN ('active', 'hidden')
                UNION ALL
                SELECT id, directory_api_v1._account_project(id, project_id), external_key
                FROM directory.account WHERE p_entity = 'account'
            ) x(id, project, key)
            WHERE p_after IS NULL OR x.id > p_after ORDER BY x.id LIMIT p_limit) e));
END
$$;

-- A page of the values of the plugin's own kind, ended ones included.
CREATE FUNCTION directory_api_v1.identifier_values_after(
    p_cx jsonb, p_kind text, p_after text, p_limit bigint
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF NOT directory_api_v1._own(v_who, p_kind) THEN
        RETURN directory_api_v1._error('invalid',
            'the plugin did not declare the identifier ' || to_jsonb(p_kind)::text);
    END IF;
    RETURN directory_api_v1._ok((SELECT COALESCE(jsonb_agg(v.value_norm ORDER BY v.value_norm), '[]') FROM (
        SELECT DISTINCT value_norm FROM directory.identifier
        WHERE kind = p_kind AND (p_after IS NULL OR value_norm > p_after)
        ORDER BY value_norm LIMIT p_limit) v));
END
$$;

-- Writes the plugin's own fields of a record; `null` removes one. `p_fields` has for `person`,
-- `organization` and `account` what the plugin's manifest says about these fields there: their
-- `classes`, and the `refusal` when a value does not fit. Returns whether something changed.
CREATE FUNCTION directory_api_v1.write_attributes(
    p_cx jsonb, p_entity uuid, p_values jsonb, p_fields jsonb
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_table text;
    r record;
    f record;
    v_changed boolean := false;
    v_state text;
    v_detail text;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF NOT directory_api_v1._from_server() THEN
        p_fields := directory_api_v1._declared_fields(v_who.source, p_values, p_fields);
    END IF;
    BEGIN
        FOREACH v_table IN ARRAY ARRAY['person', 'organization', 'account'] LOOP
            SELECT * INTO r FROM directory_api_v1._standing(v_table, p_entity);
            EXIT WHEN r.p_id IS NOT NULL;
        END LOOP;
        IF r.p_id IS NULL OR NOT r.p_open THEN
            RETURN directory_api_v1._error('not_found');
        END IF;
        IF p_fields->v_table->>'refusal' IS NOT NULL THEN
            RETURN directory_api_v1._error('invalid', p_fields->v_table->>'refusal');
        END IF;
        IF EXISTS (SELECT 1 FROM jsonb_each(p_values) v WHERE NOT directory_api_v1._own(v_who, v.key)
            OR octet_length(v.value::text) > 16384) THEN
            RETURN directory_api_v1._error('invalid', 'a field is not one of the plugin''s own');
        END IF;
        IF r.p_project IS NULL THEN
            RETURN directory_api_v1._error('not_found');
        END IF;
        FOR f IN SELECT v.key, v.value FROM jsonb_each(p_values) v ORDER BY v.key COLLATE "C" LOOP
            IF f.value = 'null' THEN
                DELETE FROM directory.attribute
                WHERE entity_id = r.p_id AND key = f.key AND source_plugin = v_who.source;
            ELSE
                INSERT INTO directory.attribute AS t (entity_id, key, project_id, value,
                    source_plugin, method, asserted_by, data_class)
                VALUES (r.p_id, f.key, r.p_project, f.value, v_who.source, 'plugin', v_who.actor_id,
                    p_fields->v_table->'classes'->>f.key)
                ON CONFLICT (entity_id, key) DO UPDATE SET project_id = EXCLUDED.project_id,
                    value = EXCLUDED.value, method = EXCLUDED.method,
                    asserted_by = EXCLUDED.asserted_by, data_class = EXCLUDED.data_class,
                    valid_from = now(), valid_to = NULL
                WHERE t.source_plugin = EXCLUDED.source_plugin AND (t.valid_to IS NOT NULL
                    OR (t.value, t.data_class) IS DISTINCT FROM (EXCLUDED.value, EXCLUDED.data_class));
            END IF;
            v_changed := v_changed OR FOUND;
        END LOOP;
        IF v_changed THEN
            IF EXISTS (SELECT 1 FROM jsonb_each(p_values) v WHERE v.value <> 'null') THEN
                PERFORM directory_api_v1._add_source(v_who, r.p_id);
            END IF;
            PERFORM directory_api_v1._drop_source(r.p_id, v_who.source);
            PERFORM directory_api_v1._push_updated(v_who, v_table, r.p_id);
        END IF;
        PERFORM directory_api_v1._settle(v_who);
    EXCEPTION WHEN OTHERS THEN
        GET STACKED DIAGNOSTICS v_state = RETURNED_SQLSTATE, v_detail = PG_EXCEPTION_DETAIL;
        RETURN directory_api_v1._caught(v_state, v_detail);
    END;
    RETURN directory_api_v1._ok(to_jsonb(v_changed));
END
$$;

-- ---- what a creation source said -----------------------------------------------------------
--
-- A statement a creation source made carries `creation_source` in its evidence.

-- Since when a creation source of the plugin creates records; null while it is off. A switch-off
-- waits for the caller's transaction, and one that begins after it sees the source off.
CREATE FUNCTION directory_api_v1.source_on_since(p_cx jsonb, p_source text, p_version text)
RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_since timestamptz;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF NOT directory_api_v1._own(v_who, p_source) THEN
        RETURN directory_api_v1._error('invalid', 'the plugin declares no such creation source');
    END IF;
    SELECT changed_at INTO v_since FROM directory.creation_source
    WHERE id = p_source AND enabled AND statement_version = p_version FOR SHARE;
    RETURN directory_api_v1._ok(to_jsonb(v_since));
END
$$;

-- A page of the addresses that the plugin's creation sources stated (`SourceStatement`).
CREATE FUNCTION directory_api_v1.source_statements_after(p_cx jsonb, p_after uuid, p_limit bigint)
RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_ids uuid[];
    v_identifiers uuid[];
BEGIN
    PERFORM pg_advisory_xact_lock_shared(x'43524d5f4d455247'::bigint);
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    SELECT array_agg(a.id), array_agg(a.identifier_id) INTO v_ids, v_identifiers FROM (
        SELECT id, identifier_id FROM directory.identifier_assertion
        WHERE source_plugin = v_who.source AND evidence ? 'creation_source'
          AND (p_after IS NULL OR id > p_after) ORDER BY id LIMIT p_limit) a;
    -- As every writer: first the address, then what is said about it.
    PERFORM 1 FROM directory.identifier WHERE id = ANY(v_identifiers) ORDER BY id FOR UPDATE;
    PERFORM 1 FROM directory.identifier_assertion WHERE id = ANY(v_ids) ORDER BY id FOR UPDATE;
    RETURN directory_api_v1._ok((
        SELECT COALESCE(jsonb_agg(jsonb_build_object('id', a.id, 'person', i.entity_id,
            'address', i.value_norm) ORDER BY a.id), '[]')
        FROM directory.identifier_assertion a JOIN directory.identifier i ON i.id = a.identifier_id
        WHERE a.id = ANY(v_ids) AND a.evidence ? 'creation_source'));
END
$$;

-- Deletes an address when nobody ever said anything else about it, and closes it when nobody
-- says so now. Returns whether it is over.
CREATE FUNCTION directory_api_v1._end_identifier(p_id uuid) RETURNS boolean
LANGUAGE plpgsql AS $$
DECLARE
    v_over boolean;
BEGIN
    DELETE FROM directory.identifier WHERE id = p_id AND NOT EXISTS
        (SELECT 1 FROM directory.identifier_assertion WHERE identifier_id = p_id);
    v_over := FOUND;
    UPDATE directory.identifier SET valid_to = now() WHERE id = p_id AND valid_to IS NULL AND NOT EXISTS
        (SELECT 1 FROM directory.identifier_assertion WHERE identifier_id = p_id AND valid_to IS NULL);
    RETURN v_over OR FOUND;
END
$$;

-- As `_end_identifier`, for a relation.
CREATE FUNCTION directory_api_v1._end_relation(p_id uuid) RETURNS boolean
LANGUAGE plpgsql AS $$
DECLARE
    v_over boolean;
BEGIN
    DELETE FROM directory.relation WHERE id = p_id AND NOT EXISTS
        (SELECT 1 FROM directory.relation_assertion WHERE relation_id = p_id);
    v_over := FOUND;
    UPDATE directory.relation SET valid_to = now() WHERE id = p_id AND valid_to IS NULL AND NOT EXISTS
        (SELECT 1 FROM directory.relation_assertion WHERE relation_id = p_id AND valid_to IS NULL);
    RETURN v_over OR FOUND;
END
$$;

-- Whether the plugin says something of its own about an entity of a merge. What the merge itself
-- copied to the record that stayed is not that record's own.
CREATE FUNCTION directory_api_v1._says_besides_merge(p_source text, p_id uuid, p_moved jsonb)
RETURNS boolean
LANGUAGE sql STABLE AS $$
    WITH copied AS (SELECT (v->>'opened')::uuid AS id
        FROM jsonb_array_elements(COALESCE(p_moved->'assertion_map', '[]')) v
        WHERE v->>'opened' IS NOT NULL)
    SELECT EXISTS (SELECT 1 FROM directory.identifier o
            JOIN directory.identifier_assertion a ON a.identifier_id = o.id
            WHERE o.entity_id = p_id AND a.source_plugin = p_source AND a.id NOT IN (SELECT id FROM copied))
        OR EXISTS (SELECT 1 FROM directory.relation o
            JOIN directory.relation_assertion a ON a.relation_id = o.id
            WHERE p_id IN (o.from_id, o.to_id) AND a.source_plugin = p_source
              AND a.id NOT IN (SELECT id FROM copied))
        OR EXISTS (SELECT 1 FROM directory.attribute x WHERE x.entity_id = p_id AND x.source_plugin = p_source)
$$;

-- Takes ended addresses, and the plugin where it said nothing else, out of what the merges of the
-- people remember: from this copy an undo gives a record its sources back.
CREATE FUNCTION directory_api_v1._forget_in_merges(
    p_source text, p_people uuid[], p_addresses text[]
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    m record;
    v_side text;
    v_snapshot jsonb;
    v_moved jsonb;
    v_ended text[];
BEGIN
    FOR m IN SELECT id, from_id, into_id, snapshot, moved FROM directory.merge_record
        WHERE from_id = ANY(p_people) OR into_id = ANY(p_people) ORDER BY id FOR UPDATE
    LOOP
        v_snapshot := m.snapshot;
        v_moved := m.moved;
        v_ended := ARRAY(SELECT a FROM unnest(p_addresses) a WHERE NOT EXISTS (
            SELECT 1 FROM directory.identifier i WHERE i.entity_id IN (m.from_id, m.into_id)
              AND i.kind = 'email' AND i.value_norm = a));
        FOREACH v_side IN ARRAY ARRAY['from', 'into'] LOOP
            IF jsonb_typeof(v_snapshot #> ARRAY[v_side, 'identifiers']) = 'array' THEN
                v_snapshot := jsonb_set(v_snapshot, ARRAY[v_side, 'identifiers'], (
                    SELECT COALESCE(jsonb_agg(t.v ORDER BY t.o), '[]')
                    FROM jsonb_array_elements(v_snapshot #> ARRAY[v_side, 'identifiers'])
                        WITH ORDINALITY t(v, o)
                    WHERE t.v->>'kind' IS DISTINCT FROM 'email'
                       OR NOT COALESCE(t.v->>'value_norm' = ANY(v_ended), false)));
            END IF;
            CONTINUE WHEN directory_api_v1._says_besides_merge(p_source,
                CASE v_side WHEN 'from' THEN m.from_id ELSE m.into_id END, m.moved);
            v_snapshot := directory_api_v1._without_source(v_snapshot,
                ARRAY[v_side, 'entity', 'sources'], p_source);
            IF v_side = 'into' THEN
                v_moved := directory_api_v1._without_source(v_moved, '{into_sources_before}', p_source);
            END IF;
        END LOOP;
        UPDATE directory.merge_record SET snapshot = v_snapshot, moved = v_moved
        WHERE id = m.id AND (v_snapshot, v_moved) IS DISTINCT FROM (m.snapshot, m.moved);
    END LOOP;
END
$$;

-- Deletes addresses that the plugin's creation sources stated, and with the last of a person
-- where the sources said that the person works. Returns how many ended.
CREATE FUNCTION directory_api_v1.end_source_statements(p_cx jsonb, p_ids uuid[]) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_ended jsonb;
    v_relations jsonb;
    v_row jsonb;
    v_over boolean;
    v_people uuid[];
    v_touched uuid[];
    v_id uuid;
BEGIN
    PERFORM pg_advisory_xact_lock_shared(x'43524d5f4d455247'::bigint);
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    WITH ended AS (DELETE FROM directory.identifier_assertion a USING directory.identifier i
        WHERE a.id = ANY(p_ids) AND a.source_plugin = v_who.source AND a.evidence ? 'creation_source'
          AND i.id = a.identifier_id
        RETURNING i.id, i.project_id, i.entity_id, i.value_norm, a.valid_to IS NULL AS was_current)
    SELECT COALESCE(jsonb_agg(to_jsonb(e) ORDER BY e.id), '[]') INTO v_ended FROM ended e;
    FOR v_row IN SELECT v FROM jsonb_array_elements(v_ended) v LOOP
        v_over := directory_api_v1._end_identifier((v_row->>'id')::uuid);
        -- One that a merge or the plugin had closed was reported then.
        IF (v_row->>'was_current')::boolean THEN
            PERFORM directory_api_v1._push_identifier(v_who, 'directory.identifier.retracted',
                (v_row->>'entity_id')::uuid,
                jsonb_build_object('identifier_id', v_row->'id', 'kind', 'email', 'closed', v_over));
        END IF;
    END LOOP;
    PERFORM directory_api_v1._crm_forget_email((v->>'project_id')::uuid, v->>'value_norm')
        FROM jsonb_array_elements(v_ended) v;
    v_people := ARRAY(SELECT DISTINCT (v->>'entity_id')::uuid FROM jsonb_array_elements(v_ended) v ORDER BY 1);

    WITH ended AS (DELETE FROM directory.relation_assertion a USING directory.relation r
        WHERE r.from_id = ANY(v_people) AND a.relation_id = r.id AND a.source_plugin = v_who.source
          AND a.evidence ? 'creation_source' AND NOT EXISTS (
            SELECT 1 FROM directory.identifier i JOIN directory.identifier_assertion s ON s.identifier_id = i.id
            WHERE i.entity_id = r.from_id AND s.source_plugin = v_who.source AND s.evidence ? 'creation_source')
        RETURNING r.id, r.kind, r.from_id, r.to_id, a.valid_to IS NULL AS was_current)
    SELECT COALESCE(jsonb_agg(to_jsonb(e) ORDER BY e.id), '[]') INTO v_relations FROM ended e;
    v_touched := v_people;
    FOR v_row IN SELECT v FROM jsonb_array_elements(v_relations) v LOOP
        v_over := directory_api_v1._end_relation((v_row->>'id')::uuid);
        IF v_over THEN
            PERFORM directory_api_v1._crm_forget_affiliation((v_row->>'from_id')::uuid, (v_row->>'to_id')::uuid);
        END IF;
        IF (v_row->>'was_current')::boolean AND v_who.emit THEN
            PERFORM directory_api_v1._push(v_who, 'directory.relation.retracted',
                directory_api_v1._about((v_row->>'from_id')::uuid),
                jsonb_build_object('relation_id', v_row->'id', 'kind', v_row->'kind',
                    'from_id', v_row->'from_id', 'to_id', v_row->'to_id', 'closed', v_over),
                (v_row->>'from_id')::uuid, (v_row->>'to_id')::uuid);
        END IF;
        v_touched := v_touched || (v_row->>'to_id')::uuid;
    END LOOP;
    PERFORM directory_api_v1._forget_in_merges(v_who.source, v_people,
        ARRAY(SELECT v->>'value_norm' FROM jsonb_array_elements(v_ended) v));
    FOREACH v_id IN ARRAY v_touched LOOP
        PERFORM directory_api_v1._drop_source(v_id, v_who.source);
    END LOOP;
    RETURN directory_api_v1._done(v_who, to_jsonb(jsonb_array_length(v_ended)));
END
$$;

-- ---- the undo of a merge -------------------------------------------------------------------

-- A refusal that is found after the first row was written: the caller takes everything back.
CREATE FUNCTION directory_api_v1._refuse(p_code text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'directory: %', p_code USING ERRCODE = 'WD002', DETAIL = p_code;
END
$$;

-- What an undo leaves as it is now (`KeptRow`).
CREATE FUNCTION directory_api_v1._kept(p_table text, p_id uuid, p_field text, p_reason text)
RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$
    SELECT jsonb_strip_nulls(jsonb_build_object('table', p_table, 'id', p_id, 'field', p_field,
        'reason', p_reason))
$$;

-- Reverses the graph's part of a merge from what the merge kept. A record that is not as the merge
-- left it refuses the undo.
CREATE FUNCTION directory_api_v1._graph_unmerge(
    p_who directory_api_v1.writer, p_loser uuid, p_winner uuid, p_trail jsonb, p_until timestamptz
) RETURNS jsonb
LANGUAGE plpgsql AS $$
BEGIN
    RETURN wrapt_foundation_v1.entity_unmerge('directory', p_loser, p_winner, p_trail, p_until,
        directory_api_v1._origin(p_who));
EXCEPTION WHEN SQLSTATE 'WP409' THEN
    PERFORM directory_api_v1._refuse('unmerge_conflict');
END
$$;

-- Closes the survivor's copies of the statements of one address or relation and opens the
-- loser's again. A copy that ended after the merge is kept, and the loser's stays closed.
CREATE FUNCTION directory_api_v1._swap_assertions(
    p_table text, p_column text, p_pairs jsonb, p_from uuid, INOUT p_kept jsonb, INOUT p_opened bigint
)
LANGUAGE plpgsql AS $$
DECLARE
    v_pair jsonb;
    v_parent uuid;
    v_rows bigint;
BEGIN
    FOR v_pair IN SELECT v FROM jsonb_array_elements(p_pairs) v WHERE v->>'table' = p_table LOOP
        EXECUTE format('SELECT %I FROM directory.%I WHERE id = $1', p_column, p_table)
            INTO v_parent USING (v_pair->>'closed')::uuid;
        CONTINUE WHEN v_parent IS DISTINCT FROM p_from;
        IF v_pair->>'opened' IS NOT NULL THEN
            EXECUTE format('UPDATE directory.%I SET valid_to = now() WHERE id = $1 AND valid_to IS NULL',
                p_table) USING (v_pair->>'opened')::uuid;
            GET DIAGNOSTICS v_rows = ROW_COUNT;
            IF v_rows = 0 THEN
                p_kept := p_kept || directory_api_v1._kept(p_table, (v_pair->>'opened')::uuid, NULL,
                    'deleted_after_merge');
                CONTINUE;
            END IF;
        END IF;
        EXECUTE format('UPDATE directory.%I SET valid_to = NULL WHERE id = $1 AND valid_to IS NOT NULL',
            p_table) USING (v_pair->>'closed')::uuid;
        GET DIAGNOSTICS v_rows = ROW_COUNT;
        p_opened := p_opened + v_rows;
        -- The merge copied the statement as it was: what differs was said since, and is kept.
        IF v_pair->>'opened' IS NOT NULL THEN
            EXECUTE format('UPDATE directory.%1$I t SET method = o.method, confidence = o.confidence,
                    evidence = o.evidence, asserted_by = o.asserted_by, data_class = o.data_class
                FROM directory.%1$I o WHERE t.id = $1 AND o.id = $2
                  AND (t.method, t.confidence, t.evidence, t.data_class)
                      IS DISTINCT FROM (o.method, o.confidence, o.evidence, o.data_class)', p_table)
                USING (v_pair->>'closed')::uuid, (v_pair->>'opened')::uuid;
        END IF;
    END LOOP;
END
$$;

-- Undoes a merge from its record: what the merge moved comes back, what changed after it keeps
-- its newer state and is listed. Answers as `UnmergeDone`, or with the refusal.
CREATE FUNCTION directory_api_v1._unmerge(p_who directory_api_v1.writer, p_record uuid) RETURNS jsonb
LANGUAGE plpgsql AS $$
DECLARE
    v_changed constant text := 'changed_after_merge';
    v_deleted constant text := 'deleted_after_merge';
    m directory.merge_record;
    l record;
    s record;
    v_moved jsonb;
    v_from jsonb;
    v_name_column text;
    v_merged_into uuid;
    v_pair jsonb;
    v_pairs jsonb;
    v_opened uuid[];
    v_kept jsonb := '[]';
    v_assertions bigint := 0;
    v_identifiers bigint := 0;
    v_relations bigint := 0;
    v_attributes bigint := 0;
    v_stayed text[] := '{}';
    r record;
    v_copy boolean;
    v_version bigint;
    v_name text;
    v_before_name text;
    v_sources text[];
    v_before text[];
    v_from_sources text[];
    v_stated text[];
    v_ends uuid[];
    v_graph jsonb;
    v_loser directory_api_v1.about;
    v_survivor directory_api_v1.about;
    v_done jsonb;
    v_plugin text;
    v_rows bigint;
BEGIN
    IF p_who.actor_id IS NULL THEN
        RETURN directory_api_v1._error('invalid', 'an undo needs an actor');
    END IF;
    SELECT * INTO m FROM directory.merge_record WHERE id = p_record FOR UPDATE;
    IF NOT FOUND THEN
        RETURN directory_api_v1._error('not_found');
    END IF;
    IF m.entity NOT IN ('person', 'organization') THEN
        RETURN directory_api_v1._error('refused', 'unmerge_unavailable');
    END IF;
    IF m.undone_at IS NOT NULL THEN
        RETURN directory_api_v1._error('refused', 'already_undone');
    END IF;
    v_moved := m.moved;
    IF m.undo_until IS NULL OR v_moved->'format' IS DISTINCT FROM '2' OR NOT v_moved ?& ARRAY['graph',
        'identifier_map', 'assertion_map', 'relation_map', 'primary_demoted', 'versions', 'into_sources_before'] THEN
        RETURN directory_api_v1._error('refused', 'unmerge_unavailable');
    END IF;
    IF now() > m.undo_until THEN
        RETURN directory_api_v1._error('refused', 'unmerge_window_closed');
    END IF;
    SELECT e.* INTO l FROM directory_api_v1._merge_ends(m.entity, ARRAY[m.from_id, m.into_id]) e
        WHERE e.id = m.from_id;
    IF NOT FOUND THEN
        RETURN directory_api_v1._error('refused', 'unmerge_unavailable');
    END IF;
    SELECT e.* INTO s FROM directory_api_v1._merge_ends(m.entity, ARRAY[m.into_id]) e;
    -- An erasure after the merge wins.
    IF NOT FOUND OR l.status = 'erased' OR s.status = 'erased' THEN
        RETURN directory_api_v1._error('refused', 'unmerge_unavailable');
    END IF;
    EXECUTE format('SELECT merged_into FROM directory.%I WHERE id = $1', m.entity)
        INTO v_merged_into USING m.from_id;
    IF l.status <> 'merged' OR v_merged_into IS DISTINCT FROM m.into_id OR s.status NOT IN ('active', 'hidden') THEN
        RETURN directory_api_v1._error('refused', 'unmerge_conflict');
    END IF;
    v_name_column := CASE m.entity WHEN 'person' THEN 'display_name' ELSE 'name' END;
    v_from := m.snapshot->'from'->'entity';
    IF COALESCE(v_from->>'status', '') NOT IN ('active', 'hidden') THEN
        RETURN directory_api_v1._error('refused', 'unmerge_unavailable');
    END IF;

    v_pairs := v_moved->'assertion_map';
    v_opened := ARRAY(SELECT (v->>'opened')::uuid FROM jsonb_array_elements(v_pairs) v
        WHERE v->>'opened' IS NOT NULL);
    PERFORM 1 FROM directory.identifier_assertion WHERE id = ANY(v_opened) OR id IN (
        SELECT (v->>'closed')::uuid FROM jsonb_array_elements(v_pairs) v) ORDER BY id FOR UPDATE;
    PERFORM 1 FROM directory.relation_assertion WHERE id = ANY(v_opened) OR id IN (
        SELECT (v->>'closed')::uuid FROM jsonb_array_elements(v_pairs) v) ORDER BY id FOR UPDATE;

    FOR v_pair IN SELECT v FROM jsonb_array_elements(v_moved->'identifier_map') v LOOP
        SELECT i.entity_id, i.kind INTO r FROM directory.identifier i
        WHERE i.id = (v_pair->>'to')::uuid AND i.valid_to IS NULL FOR UPDATE;
        IF FOUND THEN
            IF r.entity_id <> m.into_id THEN
                PERFORM directory_api_v1._refuse('unmerge_conflict');
            END IF;
            IF EXISTS (SELECT 1 FROM directory.identifier_assertion a
                WHERE a.identifier_id = (v_pair->>'to')::uuid AND a.valid_to IS NULL
                  AND a.id <> ALL(v_opened)) THEN
                IF r.kind LIKE '%.%' THEN
                    v_stayed := v_stayed || split_part(r.kind, '.', 1);
                END IF;
                v_kept := v_kept || directory_api_v1._kept('identifier', (v_pair->>'to')::uuid, NULL, v_changed);
                CONTINUE;
            END IF;
            SELECT * INTO v_kept, v_assertions FROM directory_api_v1._swap_assertions(
                'identifier_assertion', 'identifier_id', v_pairs, (v_pair->>'from')::uuid, v_kept, v_assertions);
            UPDATE directory.identifier SET valid_to = now() WHERE id = (v_pair->>'to')::uuid;
            UPDATE directory.identifier SET valid_to = NULL WHERE id = (v_pair->>'from')::uuid;
            v_identifiers := v_identifiers + 1;
        ELSE
            -- The copy ended after the merge and stays so, unless another entity has the value
            -- now, which no undo can put right. An identifier of a plugin's own kind has one
            -- writer, so where that plugin put the value since is right.
            SELECT f.kind, h.entity_id INTO r FROM directory.identifier f
            LEFT JOIN directory.identifier h ON h.project_id = f.project_id AND h.kind = f.kind
                AND h.value_norm = f.value_norm AND h.valid_to IS NULL
            WHERE f.id = (v_pair->>'from')::uuid;
            IF FOUND THEN
                IF r.kind LIKE '%.%' THEN
                    v_stayed := v_stayed || split_part(r.kind, '.', 1);
                ELSIF r.entity_id <> m.into_id THEN
                    PERFORM directory_api_v1._refuse('unmerge_conflict');
                END IF;
            END IF;
            v_kept := v_kept || directory_api_v1._kept('identifier', (v_pair->>'to')::uuid, NULL, v_deleted);
        END IF;
    END LOOP;
    -- The primary address the merge demoted is primary again, unless the survivor has one now.
    UPDATE directory.identifier i SET is_primary = true
    WHERE i.id = ANY(directory_api_v1._texts(v_moved->'primary_demoted')::uuid[])
      AND i.valid_to IS NULL AND i.entity_id = m.into_id AND NOT EXISTS (
        SELECT 1 FROM directory.identifier p WHERE p.entity_id = m.into_id AND p.kind = i.kind
          AND p.is_primary AND p.valid_to IS NULL AND p.id <> i.id);

    FOR v_pair IN SELECT v FROM jsonb_array_elements(v_moved->'relation_map') v LOOP
        IF v_pair->>'to' IS NOT NULL AND NOT (v_pair->>'reused')::boolean THEN
            PERFORM 1 FROM directory.relation WHERE id = (v_pair->>'to')::uuid AND valid_to IS NULL FOR UPDATE;
            IF NOT FOUND THEN
                v_kept := v_kept || directory_api_v1._kept('relation', (v_pair->>'to')::uuid, NULL, v_deleted);
                CONTINUE;
            END IF;
            IF EXISTS (SELECT 1 FROM directory.relation_assertion a
                WHERE a.relation_id = (v_pair->>'to')::uuid AND a.valid_to IS NULL
                  AND a.id <> ALL(v_opened)) THEN
                v_kept := v_kept || directory_api_v1._kept('relation', (v_pair->>'to')::uuid, NULL, v_changed);
                CONTINUE;
            END IF;
            SELECT * INTO v_kept, v_assertions FROM directory_api_v1._swap_assertions(
                'relation_assertion', 'relation_id', v_pairs, (v_pair->>'from')::uuid, v_kept, v_assertions);
            UPDATE directory.relation SET valid_to = now() WHERE id = (v_pair->>'to')::uuid;
        ELSE
            SELECT * INTO v_kept, v_assertions FROM directory_api_v1._swap_assertions(
                'relation_assertion', 'relation_id', v_pairs, (v_pair->>'from')::uuid, v_kept, v_assertions);
        END IF;
        IF EXISTS (SELECT 1 FROM directory.relation d JOIN directory.relation f
            ON f.id = (v_pair->>'from')::uuid AND d.project_id = f.project_id AND d.kind = f.kind
              AND d.from_id = f.from_id AND d.to_id = f.to_id
            WHERE d.valid_to IS NULL AND d.id <> f.id) THEN
            PERFORM directory_api_v1._refuse('unmerge_conflict');
        END IF;
        UPDATE directory.relation SET valid_to = NULL WHERE id = (v_pair->>'from')::uuid;
        v_relations := v_relations + 1;
    END LOOP;

    -- The fields: the survivor's copy goes and the loser's is current again. A value the plugin
    -- wrote or removed after the merge stays.
    FOR v_pair IN SELECT v FROM jsonb_array_elements(COALESCE(v_moved->'attribute_map', '[]')) v LOOP
        IF (v_pair->>'opened')::boolean THEN
            SELECT valid_to IS NULL AND valid_from = m.at INTO v_copy FROM directory.attribute
            WHERE entity_id = m.into_id AND key = v_pair->>'key' FOR UPDATE;
            IF NOT FOUND OR NOT v_copy THEN
                v_kept := v_kept || directory_api_v1._kept('attribute', NULL, v_pair->>'key',
                    CASE WHEN v_copy IS NULL THEN v_deleted ELSE v_changed END);
                v_stayed := v_stayed || split_part(v_pair->>'key', '.', 1);
                CONTINUE;
            END IF;
            DELETE FROM directory.attribute WHERE entity_id = m.into_id AND key = v_pair->>'key';
        END IF;
        UPDATE directory.attribute SET valid_to = NULL WHERE entity_id = m.from_id AND key = v_pair->>'key';
        GET DIAGNOSTICS v_rows = ROW_COUNT;
        v_attributes := v_attributes + v_rows;
    END LOOP;

    -- The markers the merge redirected point at the entity that comes back.
    EXECUTE format('UPDATE directory.%I SET merged_into = $1 WHERE id = ANY($3) AND merged_into = $2', m.entity)
        USING m.from_id, m.into_id, directory_api_v1._texts(v_moved->'graph'->'redirected')::uuid[];

    -- The survivor gets its name and sources back only while nothing edited it since.
    EXECUTE format('SELECT version, %I, sources FROM directory.%I WHERE id = $1', v_name_column, m.entity)
        INTO v_version, v_name, v_sources USING m.into_id;
    v_before_name := m.snapshot->'into'->'entity'->>v_name_column;
    v_before := ARRAY(SELECT t COLLATE "C" FROM unnest(directory_api_v1._texts(v_moved->'into_sources_before')) t ORDER BY 1);
    v_from_sources := directory_api_v1._texts(v_from->'sources');
    SELECT COALESCE(array_agg(x.source_plugin), '{}') INTO v_stated FROM (
        SELECT a.source_plugin FROM directory.identifier_assertion a
        JOIN directory.identifier i ON i.id = a.identifier_id
        WHERE i.entity_id = m.into_id AND i.valid_to IS NULL AND a.valid_to IS NULL
        UNION SELECT a.source_plugin FROM directory.relation_assertion a
        JOIN directory.relation d ON d.id = a.relation_id
        WHERE (d.from_id = m.into_id OR d.to_id = m.into_id) AND d.valid_to IS NULL AND a.valid_to IS NULL
        UNION SELECT source_plugin FROM directory.attribute
        WHERE entity_id = m.into_id AND valid_to IS NULL) x;
    IF v_version = (v_moved->'versions'->>'into_after')::bigint THEN
        -- What a plugin adds is no edit of the record (its version stays), so the plugins that
        -- came or went since the merge are read from the rows.
        v_name := v_before_name;
        v_sources := ARRAY(SELECT DISTINCT t COLLATE "C" FROM (
            SELECT unnest(v_before) INTERSECT SELECT unnest(v_sources)
            UNION SELECT unnest(v_stated)) x(t) ORDER BY 1);
    ELSE
        -- Only the sources that came from the loser alone and state nothing of the survivor go.
        v_sources := ARRAY(SELECT DISTINCT t COLLATE "C" FROM unnest(v_sources) t
            WHERE NOT (t = ANY(v_from_sources) AND t <> ALL(v_before) AND t <> ALL(v_stated)) ORDER BY 1);
        IF v_name IS DISTINCT FROM v_before_name THEN
            v_kept := v_kept || directory_api_v1._kept('field', NULL, v_name_column, v_changed);
        END IF;
        IF v_sources <> v_before THEN
            v_kept := v_kept || directory_api_v1._kept('field', NULL, 'sources', v_changed);
        END IF;
    END IF;
    EXECUTE format('UPDATE directory.%I SET %I = %s, sources = $3, version = version + 1,
            updated_at = now(), updated_by = $4, updated_via = $5 WHERE id = $1', m.entity, v_name_column,
        CASE m.entity WHEN 'person' THEN '$2' ELSE 'COALESCE($2, name)' END)
        USING m.into_id, v_name, v_sources, p_who.actor_id, p_who.actor;
    EXECUTE format('UPDATE directory.%I SET status = $2, %I = $3, sources = $4, merged_into = NULL,
            version = version + 1, updated_at = now(), updated_by = $5, updated_via = $6 WHERE id = $1',
        m.entity, v_name_column)
        USING m.from_id, v_from->>'status', v_from->>v_name_column, v_from_sources, p_who.actor_id, p_who.actor;
    FOR v_plugin IN SELECT DISTINCT t COLLATE "C" FROM unnest(v_stayed) t ORDER BY 1 LOOP
        PERFORM directory_api_v1._drop_source(m.from_id, v_plugin);
    END LOOP;

    SELECT array_agg(e.id) INTO v_ends FROM jsonb_array_elements(v_moved->'relation_map') v
    JOIN directory.relation d ON d.id = (v->>'from')::uuid
    CROSS JOIN LATERAL (VALUES (d.from_id), (d.to_id)) e(id);
    PERFORM directory_api_v1._touch(VARIADIC ARRAY[m.from_id, m.into_id] || COALESCE(v_ends, '{}'));
    v_graph := directory_api_v1._graph_unmerge(p_who, m.from_id, m.into_id, v_moved->'graph', m.undo_until);
    SELECT v_kept || COALESCE(jsonb_agg(directory_api_v1._kept('graph_link', v::uuid, NULL,
            CASE WHEN v_graph->'kept_deleted' ? v THEN v_deleted ELSE v_changed END) ORDER BY o), '[]')
        INTO v_kept FROM jsonb_array_elements_text(v_graph->'kept_links') WITH ORDINALITY t(v, o);

    v_loser := directory_api_v1._about(m.from_id);
    v_survivor := directory_api_v1._about(m.into_id);
    v_done := jsonb_build_object('merge_record', p_record, 'from_ref', v_loser.reference,
        'into_ref', v_survivor.reference, 'kept', v_kept, 'restored', jsonb_build_object(
            'identifiers', v_identifiers, 'assertions', v_assertions, 'relations', v_relations,
            'graph_links', jsonb_array_length(v_graph->'restored_links')
                + jsonb_array_length(v_graph->'recreated_links'),
            'aliases', jsonb_array_length(v_graph->'aliases'), 'attributes', v_attributes));
    UPDATE directory.merge_record SET undone_at = now(), undone_by = p_who.actor_id, undo_result = v_done
    WHERE id = p_record;
    PERFORM directory_api_v1._push(p_who, 'directory.' || m.entity || '.unmerged', v_survivor,
        jsonb_build_object('from_id', m.from_id, 'from_ref', v_loser.reference, 'into_id', m.into_id,
            'into_ref', v_survivor.reference, 'merge_record_id', p_record), m.from_id, m.into_id);
    RETURN directory_api_v1._ok(v_done);
END
$$;

-- Undoes a merge; answers as `UnmergeDone`. For the Directory itself, which checks first that the
-- caller administers both records.
CREATE FUNCTION directory_api_v1.unmerge(p_cx jsonb, p_record uuid) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_answer jsonb;
BEGIN
    PERFORM pg_advisory_xact_lock_shared(x'43524d5f4d455247'::bigint);
    v_who := directory_api_v1._begin(p_cx);
    v_answer := directory_api_v1._unmerge(v_who, p_record);
    IF v_answer ? 'ok' THEN
        PERFORM directory_api_v1._settle(v_who);
    END IF;
    RETURN v_answer;
END
$$;

-- ---- what only the Directory itself does ---------------------------------------------------
--
-- These have no right for a plugin. The Directory's own code decides first: which record an
-- address or a domain belongs to, what is erased, whether a source is on, who may do it and what
-- a hold keeps.

-- States the address or the domain of a record, and where a person works. It belongs to another
-- record when a writer took it since the caller looked: nothing of the call stays.
CREATE FUNCTION directory_api_v1._state_record(
    p_who directory_api_v1.writer, p_identifier jsonb, p_relation jsonb
) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF directory_api_v1._assert_identifier(p_who, p_identifier) ? 'Conflict' THEN
        PERFORM directory_api_v1._refuse('the address belongs to another person');
    END IF;
    IF p_relation IS NOT NULL THEN
        PERFORM directory_api_v1._assert_relation(p_who, p_relation);
    END IF;
END
$$;

-- Creates a person or an organization: {"entity": `RegisterEntity`, "row": `PersonUpsert` or
-- `OrganizationUpsert`, "source": the creation source or null, "identifier": `AssertIdentifier`,
-- "relation": `AssertRelation` or null}. Returns the number of its key.
CREATE FUNCTION directory_api_v1.create_record(p_cx jsonb, p_record jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_id uuid := (p_record->'row'->>'id')::uuid;
    v_number bigint;
    v_row jsonb;
    v_reason text;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    v_reason := directory_api_v1._address_refusal(v_who.source, jsonb_build_array(p_record->'identifier'));
    IF v_reason IS NOT NULL THEN
        RETURN directory_api_v1._error('invalid', v_reason);
    END IF;
    BEGIN
        v_number := directory_api_v1._register(p_record->'entity');
        IF v_number IS NULL THEN
            RETURN directory_api_v1._error('invalid', 'the graph refused the entity');
        END IF;
        v_row := p_record->'row' || jsonb_build_object('number', v_number);
        IF p_record->'entity'->>'kind' = 'person' THEN
            PERFORM directory_api_v1._upsert_person(v_who, v_row);
            UPDATE directory.person SET creation_source = p_record->>'source'
            WHERE id = v_id AND p_record->>'source' IS NOT NULL;
        ELSE
            PERFORM directory_api_v1._upsert_organization(v_who, v_row);
            UPDATE directory.organization SET creation_source = p_record->>'source'
            WHERE id = v_id AND p_record->>'source' IS NOT NULL;
        END IF;
        PERFORM directory_api_v1._state_record(v_who, p_record->'identifier',
            NULLIF(p_record->'relation', 'null'));
        PERFORM directory_api_v1._settle(v_who);
    EXCEPTION WHEN SQLSTATE 'WD002' THEN
        GET STACKED DIAGNOSTICS v_reason = PG_EXCEPTION_DETAIL;
        RETURN directory_api_v1._error('refused', v_reason);
    END;
    RETURN directory_api_v1._ok(to_jsonb(v_number));
END
$$;

-- States again what a source or a rule found out about a record that is there already.
CREATE FUNCTION directory_api_v1.support_record(
    p_cx jsonb, p_identifier jsonb, p_relation jsonb, p_take_over boolean
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_reason text;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    v_reason := directory_api_v1._address_refusal(v_who.source, jsonb_build_array(p_identifier));
    IF v_reason IS NOT NULL THEN
        RETURN directory_api_v1._error('invalid', v_reason);
    END IF;
    BEGIN
        IF p_take_over THEN
            PERFORM directory_api_v1._take_over(v_who, (p_identifier->>'entity_id')::uuid);
        END IF;
        PERFORM directory_api_v1._state_record(v_who, p_identifier, p_relation);
        PERFORM directory_api_v1._settle(v_who);
    EXCEPTION WHEN SQLSTATE 'WD002' THEN
        GET STACKED DIAGNOSTICS v_reason = PG_EXCEPTION_DETAIL;
        RETURN directory_api_v1._error('refused', v_reason);
    END;
    RETURN directory_api_v1._ok(NULL);
END
$$;

-- Erases the values of people. The caller holds the lock of the erasures; the graph erases its
-- own copy.
CREATE FUNCTION directory_api_v1.erase_people(p_cx jsonb, p_ids uuid[]) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_id uuid;
BEGIN
    PERFORM directory_api_v1._begin(p_cx);
    FOREACH v_id IN ARRAY p_ids LOOP
        PERFORM directory_api_v1._erase_values(v_id);
    END LOOP;
    RETURN directory_api_v1._ok(NULL);
END
$$;

-- Deletes a person whose time in the trash is over, with those that were merged into them. An
-- erased one stays as a marker.
CREATE FUNCTION directory_api_v1.purge_person(p_cx jsonb, p_id uuid) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_merged uuid[];
    v_id uuid;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    v_merged := ARRAY(SELECT id FROM directory.person WHERE merged_into = p_id AND status <> 'erased'
        ORDER BY id FOR UPDATE);
    IF v_who.graph THEN
        PERFORM directory_api_v1._graph_set_state(v_who, p_id, '{active,archived}', 'deleted');
        PERFORM directory_api_v1._graph_set_state(v_who, p_id, '{deleted}', 'purged');
        FOREACH v_id IN ARRAY v_merged LOOP
            PERFORM directory_api_v1._graph_set_state(v_who, v_id,
                '{active,archived,deleted,merged}', 'erased');
        END LOOP;
    END IF;
    PERFORM directory_api_v1._delete_entity_rows(p_id || v_merged);
    RETURN directory_api_v1._done(v_who);
END
$$;

-- Repairs the graph's copy of the openers of the next contacts after `p_after`. Returns the last
-- of them (null at the end) and how many copies changed.
CREATE FUNCTION directory_api_v1.align_openers(p_cx jsonb, p_after uuid, p_limit bigint) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_ids uuid[];
    v_differ uuid[];
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    v_ids := ARRAY(SELECT e.id FROM (SELECT id FROM directory.person
        UNION ALL SELECT id FROM directory.organization) e
        WHERE e.id > p_after ORDER BY e.id LIMIT p_limit);
    -- Only the contacts that differ are held: a transaction that changes one of the others brings
    -- its copy in line itself.
    v_differ := ARRAY(SELECT c.id FROM directory_api_v1._openers(v_ids) c
        JOIN wrapt_foundation_v1.source_resolve('directory', v_ids, 'none') e ON e.id = c.id
        WHERE e.state NOT IN ('merged', 'erased', 'purged') AND e.openers IS DISTINCT FROM c.openers);
    RETURN directory_api_v1._ok(jsonb_build_object('last', v_ids[cardinality(v_ids)],
        'changed', (directory_api_v1._align(v_who, v_differ)).p_changed));
END
$$;

-- ---- rights --------------------------------------------------------------------------------

-- Lets a role call the functions: those for what a plugin states itself, and with `p_records`
-- those that keep the Directory's own records (the CRM's part). For the migrations and for the
-- core when it installs a plugin that requires the Directory; nobody else may call it.
CREATE FUNCTION directory_api_v1._admit(p_role text, p_records boolean) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    f record;
BEGIN
    EXECUTE format('GRANT USAGE ON SCHEMA directory_api_v1 TO %I', p_role);
    FOR f IN SELECT p.oid::regprocedure AS signature FROM pg_proc p
        WHERE p.pronamespace = 'directory_api_v1'::regnamespace AND p.proname NOT LIKE '\_%'
          AND p.proname NOT IN ('unmerge', 'create_record', 'support_record', 'erase_people',
            'purge_person', 'align_openers')
          AND (p_records OR p.proname IN ('assert_identifier', 'retract_identifier',
            'assert_relation', 'retract_relation', 'place_identifiers', 'forget_identifiers',
            'identified_after', 'identifier_values_after', 'write_attributes',
            'source_on_since', 'source_statements_after', 'end_source_statements', 'purge_source',
            'source_made'))
    LOOP
        EXECUTE format('GRANT EXECUTE ON FUNCTION %s TO %I', f.signature, p_role);
    END LOOP;
END
$$;

REVOKE ALL ON ALL FUNCTIONS IN SCHEMA directory_api_v1 FROM PUBLIC;

-- The Directory itself uses the rules one by one, inside its own transactions.
GRANT USAGE ON SCHEMA directory_api_v1 TO harness_directory;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA directory_api_v1 TO harness_directory;

-- The plugins that require the Directory. A role that is not in this database belongs to a
-- plugin that is not here.
DO $$
DECLARE
    v_role text;
BEGIN
    FOR v_role IN SELECT rolname FROM pg_roles WHERE rolname IN ('harness_crm', 'harness_analytics',
        'harness_web', 'harness_product', 'harness_revenue', 'harness_meetings', 'harness_campaigns',
        'harness_outreach')
    LOOP
        PERFORM directory_api_v1._admit(v_role, v_role = 'harness_crm');
    END LOOP;
END
$$;
