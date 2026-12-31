-- The Directory's write functions for other plugins, part 2: the rules, and the functions the CRM
-- calls inside its own transaction.
--
-- One set of rules: the server's `DirectoryWriter` calls the same functions. Each public function
-- takes the call's context first (`plugin`, `actor`, `actor_id`, `correlation_id`, `emit`, `graph`)
-- and answers `{"ok": <value>}`, or `{"error": {"code", "detail"}}` for an expected refusal. A
-- refusal is found before the first row is written, so the caller can go on with its transaction.
-- Everything else is an ordinary error and ends the transaction.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- ---- one call ------------------------------------------------------------------------------
--
-- A call collects the contacts whose sources or statements it changed and the events it will
-- send, in two settings of the transaction, and settles both at its end. `_begin` empties them,
-- and only the functions here write drafts, so a caller cannot add an event of its own.

CREATE FUNCTION directory_api_v1._begin(p_cx jsonb) RETURNS directory_api_v1.writer
LANGUAGE plpgsql AS $$
DECLARE
    v_who directory_api_v1.writer;
    -- Only the server may leave out the events or the graph, not a plugin with its own login.
    v_whole boolean := wrapt_foundation_v1.session_owner() NOT IN ('@core', '@module');
BEGIN
    v_who.source := directory_api_v1._caller(p_cx->>'plugin');
    v_who.actor_id := (p_cx->>'actor_id')::uuid;
    v_who.actor := NULLIF(p_cx->'actor', 'null');
    v_who.correlation := (p_cx->>'correlation_id')::uuid;
    v_who.emit := v_whole OR COALESCE((p_cx->>'emit')::boolean, true);
    v_who.graph := v_whole OR COALESCE((p_cx->>'graph')::boolean, true);
    PERFORM set_config('directory_api.touched', '', true), set_config('directory_api.out', '', true);
    RETURN v_who;
END
$$;

CREATE FUNCTION directory_api_v1._ok(p_value jsonb) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$ SELECT jsonb_build_object('ok', p_value) $$;

CREATE FUNCTION directory_api_v1._error(p_code text, p_detail text DEFAULT NULL) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$
    SELECT jsonb_build_object('error', jsonb_build_object('code', p_code, 'detail', p_detail))
$$;

-- Whether a purge of the Directory runs. The lock makes the purge wait for this transaction.
CREATE FUNCTION directory_api_v1._fenced() RETURNS boolean
LANGUAGE plpgsql AS $$
DECLARE
    v_fenced boolean;
BEGIN
    SELECT purging_since IS NOT NULL INTO STRICT v_fenced FROM directory.purge_fence FOR SHARE;
    RETURN v_fenced;
END
$$;

-- Who may open the contacts may have changed: their sources, their class, or what a plugin
-- states about them. The transaction then holds them to its end.
CREATE FUNCTION directory_api_v1._touch(VARIADIC p_ids uuid[]) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF cardinality(p_ids) > 0 THEN
        PERFORM set_config('directory_api.touched', concat_ws(',',
            NULLIF(current_setting('directory_api.touched', true), ''), array_to_string(p_ids, ',')), true);
    END IF;
END
$$;

-- The plugin states something else about the contacts. What the CRM states opens nothing beyond
-- what it opens as a source.
CREATE FUNCTION directory_api_v1._restated(p_who directory_api_v1.writer, VARIADIC p_ids uuid[])
RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF p_who.source <> 'crm' THEN
        PERFORM directory_api_v1._touch(VARIADIC p_ids);
    END IF;
END
$$;

-- Queues an event about `p_about` that reaches who may see every one of `p_contacts`. An account
-- whose key is no valid reference gets none: a missing event must not fail the write.
CREATE FUNCTION directory_api_v1._push(
    p_who directory_api_v1.writer, p_type text, p_about directory_api_v1.about, p_payload jsonb,
    VARIADIC p_contacts uuid[]
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_ref text := p_about.reference;
BEGIN
    IF NOT p_who.emit OR p_about.id IS NULL THEN
        RETURN;
    END IF;
    IF v_ref !~ '^[PC]-[0-9]+$' THEN
        IF v_ref !~ '^[A-Za-z][A-Za-z0-9_]*:[A-Za-z0-9_.:-]{1,200}$' THEN
            RETURN;
        END IF;
        v_ref := lower(split_part(v_ref, ':', 1)) || substr(v_ref, strpos(v_ref, ':'));
    END IF;
    PERFORM set_config('directory_api.out', concat_ws(chr(30),
        NULLIF(current_setting('directory_api.out', true), ''),
        jsonb_build_object('type', p_type, 'id', p_about.id, 'ref', v_ref,
            'version', p_about.version, 'acl', p_about.acl,
            'payload', p_payload || jsonb_build_object('source_plugin', p_who.source),
            'contacts', to_jsonb(p_contacts))::text), true);
END
$$;

-- ---- who opens a contact -------------------------------------------------------------------

-- The modules a plugin is read through (`opener_modules` of the server).
CREATE FUNCTION directory_api_v1._opener_modules(p_plugin text) RETURNS text[]
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE p_plugin
        WHEN 'analytics' THEN ARRAY['web', 'product']
        WHEN 'web-analytics' THEN ARRAY['web']
        WHEN 'product-analytics' THEN ARRAY['product']
        WHEN 'mail' THEN ARRAY['outreach']
        ELSE ARRAY[p_plugin] END
$$;

-- Who may open the people and organizations among `p_ids`, as the Directory's tables are now:
-- one opener, `plugin/module/class`, for each source, module it is read through and data class of
-- its statements. The CRM's has the class of the row, also none. A statement of another plugin
-- that names no class counts as personal data. A field, or an identifier of a plugin's own kind
-- (its name has a dot), says nothing about who the contact is: a plugin that added only those
-- opens the contact with the class of the row. A contact without a source has one opener that
-- names no plugin.
CREATE FUNCTION directory_api_v1._openers(p_ids uuid[]) RETURNS TABLE (id uuid, openers text[])
LANGUAGE sql STABLE AS $$
    WITH stated AS MATERIALIZED (
        SELECT DISTINCT s.id, s.plugin, COALESCE(s.class, 'crm.pii') AS class FROM (
            SELECT i.entity_id AS id, a.source_plugin AS plugin, a.data_class AS class
            FROM directory.identifier i
            JOIN directory.identifier_assertion a ON a.identifier_id = i.id
            WHERE i.entity_id = ANY(p_ids) AND i.kind NOT LIKE '%.%'
              AND i.valid_to IS NULL AND a.valid_to IS NULL
            UNION ALL
            SELECT r.from_id, a.source_plugin, a.data_class FROM directory.relation r
            JOIN directory.relation_assertion a ON a.relation_id = r.id
            WHERE r.from_id = ANY(p_ids) AND r.valid_to IS NULL AND a.valid_to IS NULL
            UNION ALL
            SELECT r.to_id, a.source_plugin, a.data_class FROM directory.relation r
            JOIN directory.relation_assertion a ON a.relation_id = r.id
            WHERE r.to_id = ANY(p_ids) AND r.valid_to IS NULL AND a.valid_to IS NULL
        ) s WHERE s.plugin <> 'crm'
    ), contact AS (
        SELECT p.id, p.sources, p.data_class FROM directory.person p WHERE p.id = ANY(p_ids)
        UNION ALL
        SELECT o.id, o.sources, o.data_class FROM directory.organization o WHERE o.id = ANY(p_ids)
    )
    SELECT c.id, CASE WHEN c.sources = '{}' THEN ARRAY['//' || COALESCE(c.data_class, 'crm.pii')]
        ELSE ARRAY(
            SELECT o.plugin || '/' || o.module || '/' || o.class FROM (
                SELECT DISTINCT s.plugin, m.module, k.class
                FROM unnest(c.sources) s(plugin)
                CROSS JOIN LATERAL unnest(directory_api_v1._opener_modules(s.plugin)) m(module)
                CROSS JOIN LATERAL (
                    SELECT COALESCE(c.data_class, '') AS class WHERE s.plugin = 'crm'
                    UNION ALL
                    SELECT t.class FROM stated t WHERE t.id = c.id AND t.plugin = s.plugin
                    UNION ALL
                    SELECT COALESCE(c.data_class, 'crm.pii') WHERE s.plugin <> 'crm' AND NOT EXISTS (
                        SELECT 1 FROM stated t WHERE t.id = c.id AND t.plugin = s.plugin)
                ) k
            ) o ORDER BY o.plugin COLLATE "C", o.module COLLATE "C", o.class COLLATE "C") END
    FROM contact c
$$;

-- Brings the graph's copy of the openers in line with what is stated about the contacts. Returns
-- the openers, and how many copies changed.
--
-- The contacts are held first, also those that turn out not to change: two transactions that each
-- withdraw one of two statements both see the other's and would both leave the copy as it is.
-- With the lock the second one reads what the first one committed.
CREATE FUNCTION directory_api_v1._align(
    p_who directory_api_v1.writer, p_ids uuid[], OUT p_known jsonb, OUT p_changed bigint
)
LANGUAGE plpgsql AS $$
DECLARE
    v_stored jsonb;
    o record;
BEGIN
    p_known := '{}';
    p_changed := 0;
    IF p_ids = '{}' THEN
        RETURN;
    END IF;
    SELECT COALESCE(jsonb_object_agg(e.id, e.openers), '{}') INTO v_stored
    FROM wrapt_foundation_v1.source_resolve('directory', p_ids, 'no_key_update') e
    WHERE e.state NOT IN ('merged', 'erased', 'purged');
    FOR o IN SELECT c.id, c.openers FROM directory_api_v1._openers(p_ids) c ORDER BY c.id LOOP
        p_known := p_known || jsonb_build_object(o.id, o.openers);
        IF v_stored ? o.id::text AND v_stored->o.id::text <> to_jsonb(o.openers)
            AND wrapt_foundation_v1.entity_openers_set('directory', o.id, o.openers,
                directory_api_v1._origin(p_who)) <> 'same' THEN
            p_changed := p_changed + 1;
        END IF;
    END LOOP;
END
$$;

-- Ends a call: the graph's copy of the openers follows the contacts it touched, and its events
-- are written, each with the openers of the contacts it is about.
CREATE FUNCTION directory_api_v1._settle(p_who directory_api_v1.writer) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_touched uuid[] := ARRAY(SELECT DISTINCT t::uuid FROM unnest(string_to_array(
        NULLIF(current_setting('directory_api.touched', true), ''), ',')) t ORDER BY 1);
    v_out text[] := string_to_array(
        NULLIF(current_setting('directory_api.out', true), ''), chr(30));
    v_known jsonb := '{}';
    v_events jsonb := '[]';
    v_line text;
    v_draft jsonb;
    v_contact uuid;
    v_about directory_api_v1.about;
BEGIN
    PERFORM set_config('directory_api.touched', '', true), set_config('directory_api.out', '', true);
    IF p_who.graph THEN
        v_known := (directory_api_v1._align(p_who, v_touched)).p_known;
    END IF;
    IF v_out IS NULL THEN
        RETURN;
    END IF;
    SELECT v_known || COALESCE(jsonb_object_agg(k.id, k.openers), '{}') INTO v_known
    FROM directory_api_v1._openers(ARRAY(
        SELECT DISTINCT c::uuid FROM unnest(v_out) l
        CROSS JOIN LATERAL jsonb_array_elements_text(l::jsonb->'contacts') c
        WHERE NOT v_known ? c)) k;
    FOREACH v_line IN ARRAY v_out LOOP
        v_draft := v_line::jsonb;
        v_about.id := (v_draft->>'id')::uuid;
        v_about.reference := v_draft->>'ref';
        v_about.version := (v_draft->>'version')::bigint;
        v_about.acl := v_draft->'acl';
        FOR v_contact IN SELECT c::uuid FROM jsonb_array_elements_text(v_draft->'contacts') c LOOP
            IF v_known ? v_contact::text THEN
                v_about.acl := directory_api_v1._acl_about(v_about.acl, v_contact,
                    directory_api_v1._texts(v_known->v_contact::text), v_contact = v_about.id);
            END IF;
        END LOOP;
        v_events := v_events || jsonb_build_array(jsonb_build_object('type', v_draft->'type',
            'schema_version', 1, 'actor', p_who.actor, 'subject_ref', v_about.reference,
            'subject_id', v_about.id, 'subject_version', v_about.version,
            'payload', v_draft->'payload', 'acl', v_about.acl, 'correlation_id', p_who.correlation));
    END LOOP;
    PERFORM wrapt_foundation_v1.event_publish('directory', v_events);
END
$$;

-- Settles the call and answers.
CREATE FUNCTION directory_api_v1._done(p_who directory_api_v1.writer, p_value jsonb DEFAULT NULL)
RETURNS jsonb
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM directory_api_v1._settle(p_who);
    RETURN directory_api_v1._ok(p_value);
END
$$;

-- ---- people, organizations and accounts ----------------------------------------------------

-- What an event is about: the person, organization or account with the id. All null without one.
CREATE FUNCTION directory_api_v1._about(p_id uuid) RETURNS directory_api_v1.about
LANGUAGE plpgsql STABLE AS $$
DECLARE
    v_about directory_api_v1.about;
BEGIN
    SELECT p_id, r.reference, r.version, directory_api_v1._acl(r.visibility, r.principals, r.class, r.project)
    INTO v_about.id, v_about.reference, v_about.version, v_about.acl FROM (
        SELECT 'P-' || number, version, visibility, acl_principals, data_class, project_id
        FROM directory.person WHERE id = p_id
        UNION ALL
        SELECT 'C-' || number, version, visibility, acl_principals, data_class, project_id
        FROM directory.organization WHERE id = p_id
        UNION ALL
        SELECT external_key, NULL, 'org', '{}', NULL, project_id
        FROM directory.account WHERE id = p_id
    ) r (reference, version, visibility, principals, class, project);
    RETURN v_about;
END
$$;

-- `directory.<kind>.updated` for the entity as it is now.
CREATE FUNCTION directory_api_v1._push_updated(
    p_who directory_api_v1.writer, p_kind text, p_id uuid
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_about directory_api_v1.about;
BEGIN
    IF p_who.emit THEN
        v_about := directory_api_v1._about(p_id);
        PERFORM directory_api_v1._push(p_who, 'directory.' || p_kind || '.updated', v_about,
            jsonb_build_object('id', p_id, 'ref', v_about.reference), p_id);
    END IF;
END
$$;

-- A source list with one more source, in order.
CREATE FUNCTION directory_api_v1._with_source(p_sources text[], p_source text) RETURNS text[]
LANGUAGE sql IMMUTABLE AS $$
    SELECT array_agg(DISTINCT s ORDER BY s) FROM unnest(array_append(p_sources, p_source)) s
$$;

-- The plugin states something about the entity, so it is one of its sources.
CREATE FUNCTION directory_api_v1._add_source(p_who directory_api_v1.writer, p_id uuid) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    s text := p_who.source;
BEGIN
    UPDATE directory.person SET sources = directory_api_v1._with_source(sources, s)
    WHERE id = p_id AND NOT (s = ANY(sources));
    IF FOUND THEN PERFORM directory_api_v1._touch(p_id); END IF;
    UPDATE directory.organization SET sources = directory_api_v1._with_source(sources, s)
    WHERE id = p_id AND NOT (s = ANY(sources));
    IF FOUND THEN PERFORM directory_api_v1._touch(p_id); END IF;
    UPDATE directory.account SET sources = directory_api_v1._with_source(sources, s)
    WHERE id = p_id AND NOT (s = ANY(sources));
    IF FOUND THEN PERFORM directory_api_v1._touch(p_id); END IF;
END
$$;

-- The event of a written person or organization: created, erased or updated.
CREATE FUNCTION directory_api_v1._push_upserted(
    p_who directory_api_v1.writer, p_kind text, p_about directory_api_v1.about, p_number bigint,
    p_before text, p_status text
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_payload jsonb := jsonb_build_object('id', p_about.id, 'ref', p_about.reference);
    v_event text := 'updated';
BEGIN
    IF p_before IS NULL THEN
        v_event := 'created';
        v_payload := v_payload || jsonb_build_object('number', p_number);
    ELSIF p_status = 'erased' AND p_before <> 'erased' THEN
        v_event := 'erased';
    END IF;
    PERFORM directory_api_v1._push(p_who, 'directory.' || p_kind || '.' || v_event, p_about,
        v_payload, p_about.id);
END
$$;

-- Writes a person as the caller has it (`PersonUpsert`). Nothing happens when the row says the
-- same already.
CREATE FUNCTION directory_api_v1._upsert_person(p_who directory_api_v1.writer, p_person jsonb)
RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    n directory.person := jsonb_populate_record(NULL::directory.person,
        (p_person - 'standard') || (p_person->'standard'));
    v_before text;
    v_about directory_api_v1.about;
BEGIN
    IF p_who.emit THEN
        SELECT status INTO v_before FROM directory.person WHERE id = n.id;
    END IF;
    INSERT INTO directory.person AS t (id, number, project_id, version, visibility, acl_principals,
        data_class, created_at, updated_at, created_by, updated_by, created_via, updated_via,
        archived_at, deleted_at, display_name, status, merged_into, sources)
    VALUES (n.id, n.number, n.project_id, n.version, n.visibility, n.acl_principals, n.data_class,
        n.created_at, n.updated_at, n.created_by, n.updated_by, n.created_via, n.updated_via,
        n.archived_at, n.deleted_at, n.display_name, n.status, n.merged_into, ARRAY[p_who.source])
    ON CONFLICT (id) DO UPDATE SET number = EXCLUDED.number, project_id = EXCLUDED.project_id,
        version = EXCLUDED.version, visibility = EXCLUDED.visibility,
        acl_principals = EXCLUDED.acl_principals, data_class = EXCLUDED.data_class,
        created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at,
        created_by = EXCLUDED.created_by, updated_by = EXCLUDED.updated_by,
        created_via = EXCLUDED.created_via, updated_via = EXCLUDED.updated_via,
        archived_at = EXCLUDED.archived_at, deleted_at = EXCLUDED.deleted_at,
        display_name = EXCLUDED.display_name, status = EXCLUDED.status,
        merged_into = EXCLUDED.merged_into,
        sources = directory_api_v1._with_source(t.sources, p_who.source)
    WHERE (t.number, t.project_id, t.version, t.visibility, t.acl_principals, t.data_class,
            t.created_at, t.updated_at, t.created_by, t.updated_by, t.created_via, t.updated_via,
            t.archived_at, t.deleted_at, t.display_name, t.status, t.merged_into)
        IS DISTINCT FROM
          (EXCLUDED.number, EXCLUDED.project_id, EXCLUDED.version, EXCLUDED.visibility,
            EXCLUDED.acl_principals, EXCLUDED.data_class, EXCLUDED.created_at, EXCLUDED.updated_at,
            EXCLUDED.created_by, EXCLUDED.updated_by, EXCLUDED.created_via, EXCLUDED.updated_via,
            EXCLUDED.archived_at, EXCLUDED.deleted_at, EXCLUDED.display_name, EXCLUDED.status,
            EXCLUDED.merged_into)
        OR NOT (p_who.source = ANY(t.sources));
    IF FOUND THEN
        PERFORM directory_api_v1._touch(n.id);
        v_about.id := n.id;
        v_about.reference := 'P-' || n.number;
        v_about.version := n.version;
        v_about.acl := directory_api_v1._acl(n.visibility, n.acl_principals, n.data_class, n.project_id);
        PERFORM directory_api_v1._push_upserted(p_who, 'person', v_about, n.number, v_before, n.status);
    END IF;
END
$$;

-- Writes an organization as the caller has it (`OrganizationUpsert`), which also ends the
-- caller's own trash of it.
CREATE FUNCTION directory_api_v1._upsert_organization(
    p_who directory_api_v1.writer, p_organization jsonb
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    n directory.organization := jsonb_populate_record(NULL::directory.organization,
        (p_organization - 'standard') || (p_organization->'standard'));
    v_before text;
    v_about directory_api_v1.about;
BEGIN
    IF p_who.emit THEN
        SELECT status INTO v_before FROM directory.organization WHERE id = n.id;
    END IF;
    INSERT INTO directory.organization AS t (id, number, project_id, version, visibility,
        acl_principals, data_class, created_at, updated_at, created_by, updated_by, created_via,
        updated_via, archived_at, deleted_at, name, website, status, merged_into, sources)
    VALUES (n.id, n.number, n.project_id, n.version, n.visibility, n.acl_principals, n.data_class,
        n.created_at, n.updated_at, n.created_by, n.updated_by, n.created_via, n.updated_via,
        n.archived_at, n.deleted_at, n.name, n.website, n.status, n.merged_into, ARRAY[p_who.source])
    ON CONFLICT (id) DO UPDATE SET number = EXCLUDED.number, project_id = EXCLUDED.project_id,
        version = EXCLUDED.version, visibility = EXCLUDED.visibility,
        acl_principals = EXCLUDED.acl_principals, data_class = EXCLUDED.data_class,
        created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at,
        created_by = EXCLUDED.created_by, updated_by = EXCLUDED.updated_by,
        created_via = EXCLUDED.created_via, updated_via = EXCLUDED.updated_via,
        archived_at = EXCLUDED.archived_at, deleted_at = EXCLUDED.deleted_at,
        name = EXCLUDED.name, website = EXCLUDED.website, status = EXCLUDED.status,
        merged_into = EXCLUDED.merged_into, trashed_by = array_remove(t.trashed_by, p_who.source),
        sources = directory_api_v1._with_source(t.sources, p_who.source)
    WHERE (t.number, t.project_id, t.version, t.visibility, t.acl_principals, t.data_class,
            t.created_at, t.updated_at, t.created_by, t.updated_by, t.created_via, t.updated_via,
            t.archived_at, t.deleted_at, t.name, t.website, t.status, t.merged_into)
        IS DISTINCT FROM
          (EXCLUDED.number, EXCLUDED.project_id, EXCLUDED.version, EXCLUDED.visibility,
            EXCLUDED.acl_principals, EXCLUDED.data_class, EXCLUDED.created_at, EXCLUDED.updated_at,
            EXCLUDED.created_by, EXCLUDED.updated_by, EXCLUDED.created_via, EXCLUDED.updated_via,
            EXCLUDED.archived_at, EXCLUDED.deleted_at, EXCLUDED.name, EXCLUDED.website,
            EXCLUDED.status, EXCLUDED.merged_into)
        OR NOT (p_who.source = ANY(t.sources));
    IF FOUND THEN
        PERFORM directory_api_v1._touch(n.id);
        v_about.id := n.id;
        v_about.reference := 'C-' || n.number;
        v_about.version := n.version;
        v_about.acl := directory_api_v1._acl(n.visibility, n.acl_principals, n.data_class, n.project_id);
        PERFORM directory_api_v1._push_upserted(p_who, 'organization', v_about, n.number, v_before,
            n.status);
    END IF;
END
$$;

-- Writes an account of an outside system (`AccountUpsert`) and returns its id.
CREATE FUNCTION directory_api_v1._upsert_account(p_who directory_api_v1.writer, p_account jsonb)
RETURNS uuid
LANGUAGE plpgsql AS $$
DECLARE
    v_project uuid := (p_account->>'project_id')::uuid;
    v_name text := p_account->>'name';
    v_key text := (p_account->>'namespace') || ':' || (p_account->>'account_id');
    v_id uuid;
    v_inserted boolean;
    v_changed boolean;
    v_payload jsonb;
BEGIN
    INSERT INTO directory.account (id, project_id, namespace, external_key, name, sources)
    VALUES (wrapt_foundation_v1.next_id(), v_project, p_account->>'namespace', v_key, v_name,
        ARRAY[p_who.source])
    ON CONFLICT (external_key) DO NOTHING;
    v_inserted := FOUND;
    SELECT id INTO STRICT v_id FROM directory.account WHERE external_key = v_key;
    UPDATE directory.account SET project_id = v_project, name = v_name, updated_at = now(),
        sources = directory_api_v1._with_source(sources, p_who.source)
    WHERE id = v_id AND ((project_id, name) IS DISTINCT FROM (v_project, v_name)
        OR NOT (p_who.source = ANY(sources)));
    v_changed := FOUND;
    v_payload := jsonb_build_object('id', v_id, 'ref', v_key);
    IF v_inserted THEN
        PERFORM directory_api_v1._push(p_who, 'directory.account.created',
            directory_api_v1._about(v_id), v_payload || '{"number": null}', v_id);
    ELSIF v_changed THEN
        PERFORM directory_api_v1._push(p_who, 'directory.account.updated',
            directory_api_v1._about(v_id), v_payload, v_id);
    END IF;
    RETURN v_id;
END
$$;

-- ---- statements: identifiers and relations -------------------------------------------------

-- Adds or refreshes the plugin's current statement of an identifier. A manual statement is never
-- replaced by an automatic one; a manual one replaces an automatic one. Returns `new` when the
-- plugin had none, `reclassed` when it has another data class now, else `same`.
CREATE FUNCTION directory_api_v1._support_identifier(
    p_who directory_api_v1.writer, p_identifier uuid, p_project uuid, p_method text,
    p_confidence real, p_evidence jsonb, p_class text
) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    a directory.identifier_assertion;
BEGIN
    SELECT * INTO a FROM directory.identifier_assertion
    WHERE identifier_id = p_identifier AND source_plugin = p_who.source AND valid_to IS NULL FOR UPDATE;
    IF NOT FOUND THEN
        INSERT INTO directory.identifier_assertion (id, identifier_id, project_id, source_plugin,
            method, confidence, evidence, asserted_by, data_class)
        VALUES (wrapt_foundation_v1.next_id(), p_identifier, p_project, p_who.source, p_method,
            p_confidence, p_evidence, p_who.actor_id, p_class);
        RETURN 'new';
    END IF;
    IF a.method = 'manual' AND p_method <> 'manual' THEN
        RETURN 'same';
    END IF;
    UPDATE directory.identifier_assertion SET method = p_method, confidence = p_confidence,
        evidence = p_evidence, asserted_by = p_who.actor_id, data_class = p_class
    WHERE id = a.id AND (method, confidence, evidence, asserted_by, data_class)
        IS DISTINCT FROM (p_method, p_confidence, p_evidence, p_who.actor_id, p_class);
    RETURN CASE WHEN a.data_class IS NOT DISTINCT FROM p_class THEN 'same' ELSE 'reclassed' END;
END
$$;

-- As `_support_identifier`, for a relation.
CREATE FUNCTION directory_api_v1._support_relation(
    p_who directory_api_v1.writer, p_relation uuid, p_project uuid, p_method text,
    p_confidence real, p_evidence jsonb, p_class text, p_valid_from timestamptz
) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    a directory.relation_assertion;
BEGIN
    SELECT * INTO a FROM directory.relation_assertion
    WHERE relation_id = p_relation AND source_plugin = p_who.source AND valid_to IS NULL FOR UPDATE;
    IF NOT FOUND THEN
        INSERT INTO directory.relation_assertion (id, relation_id, project_id, source_plugin,
            method, confidence, evidence, asserted_by, data_class, valid_from)
        VALUES (wrapt_foundation_v1.next_id(), p_relation, p_project, p_who.source, p_method,
            p_confidence, p_evidence, p_who.actor_id, p_class, COALESCE(p_valid_from, now()));
        RETURN 'new';
    END IF;
    IF a.method = 'manual' AND p_method <> 'manual' THEN
        RETURN 'same';
    END IF;
    UPDATE directory.relation_assertion SET method = p_method, confidence = p_confidence,
        evidence = p_evidence, asserted_by = p_who.actor_id, data_class = p_class
    WHERE id = a.id AND (method, confidence, evidence, asserted_by, data_class)
        IS DISTINCT FROM (p_method, p_confidence, p_evidence, p_who.actor_id, p_class);
    RETURN CASE WHEN a.data_class IS NOT DISTINCT FROM p_class THEN 'same' ELSE 'reclassed' END;
END
$$;

-- Whether a plugin may give a statement the data class: none, one of Wrapt, or one of its own. The
-- class decides who may open the contact through the plugin, and an empty one asks for none.
CREATE FUNCTION directory_api_v1._class_fits(p_plugin text, p_class text) RETURNS boolean
LANGUAGE sql IMMUTABLE AS $$
    SELECT p_class IS NULL
        OR p_class IN ('revenue', 'crm.pii', 'recordings.private', 'analytics.pii', 'secrets')
        OR (starts_with(p_class, p_plugin || ':') AND p_class ~ '^[a-z0-9-]+:[a-z0-9._-]+$')
$$;

-- Whether a value of the kind is stated as an address. The kinds that plugins declare have
-- functions of their own, which keep every plugin inside its own names.
CREATE FUNCTION directory_api_v1._address_kind(p_kind text) RETURNS boolean
LANGUAGE sql IMMUTABLE AS $$ SELECT COALESCE(p_kind IN ('email', 'domain'), false) $$;

-- Why the plugin cannot state one of the addresses (`AssertIdentifier`); null when it can.
CREATE FUNCTION directory_api_v1._address_refusal(p_plugin text, p_identifiers jsonb) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN NOT bool_and(directory_api_v1._address_kind(v->>'kind'))
            THEN 'only an email address or a domain is stated this way'
        WHEN NOT bool_and(COALESCE(char_length(v->>'value'), 0) BETWEEN 1 AND 500)
            THEN 'an identifier value is 1 to 500 characters'
        WHEN NOT bool_and(directory_api_v1._class_fits(p_plugin, v->>'data_class'))
            THEN 'the data class is not one of Wrapt or of the plugin' END
    FROM jsonb_array_elements(p_identifiers) v
$$;

-- Holds the records a statement is about, so that no merge or erasure passes by between two of its
-- steps. Statements do not wait for each other here. It comes before every lock on what is stated,
-- as in a merge.
CREATE FUNCTION directory_api_v1._hold(VARIADIC p_ids uuid[]) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM directory.person WHERE id = ANY(p_ids) ORDER BY id FOR KEY SHARE;
    PERFORM 1 FROM directory.organization WHERE id = ANY(p_ids) ORDER BY id FOR KEY SHARE;
    PERFORM 1 FROM directory.account WHERE id = ANY(p_ids) ORDER BY id FOR KEY SHARE;
END
$$;

-- Waits for the statements about records that are about to go, so that what they add goes too.
CREATE FUNCTION directory_api_v1._hold_alone(VARIADIC p_ids uuid[]) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM directory.person WHERE id = ANY(p_ids) ORDER BY id FOR UPDATE;
    PERFORM 1 FROM directory.organization WHERE id = ANY(p_ids) ORDER BY id FOR UPDATE;
    PERFORM 1 FROM directory.account WHERE id = ANY(p_ids) ORDER BY id FOR UPDATE;
END
$$;

-- Whether something can be said about every one of the records, which are then held: they are in
-- the project, and none was merged away or erased. An account without a project is in every one.
CREATE FUNCTION directory_api_v1._standing_in(p_project uuid, VARIADIC p_ids uuid[]) RETURNS boolean
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM directory_api_v1._hold(VARIADIC p_ids);
    RETURN NOT EXISTS (SELECT 1 FROM unnest(p_ids) i(id) WHERE NOT EXISTS (
        SELECT 1 FROM directory.person p
        WHERE p.id = i.id AND p.project_id = p_project AND p.status NOT IN ('merged', 'erased')
        UNION ALL
        SELECT 1 FROM directory.organization o
        WHERE o.id = i.id AND o.project_id = p_project AND o.status NOT IN ('merged', 'erased')
        UNION ALL
        SELECT 1 FROM directory.account a
        WHERE a.id = i.id AND COALESCE(a.project_id, p_project) = p_project));
END
$$;

-- States that an entity has an address or a domain (`AssertIdentifier`) and answers as
-- `AssertOutcome`. A value belongs to one entity of a project: one that another entity has stays
-- there, and the refusal is a decision that names the row, never the value. With `p_add_only` a
-- value that another plugin states too keeps its match key, and whether it is the first one.
CREATE FUNCTION directory_api_v1._assert_identifier(
    p_who directory_api_v1.writer, a jsonb, p_add_only boolean DEFAULT false
) RETURNS jsonb
LANGUAGE plpgsql AS $$
DECLARE
    v_project uuid := (a->>'project_id')::uuid;
    v_entity uuid := (a->>'entity_id')::uuid;
    v_kind text := a->>'kind';
    v_primary boolean := (a->>'is_primary')::boolean;
    v_id uuid;
    v_owner uuid;
    v_known boolean;
    v_said text;
    v_about directory_api_v1.about;
BEGIN
    PERFORM directory_api_v1._hold(v_entity);
    SELECT id, entity_id INTO v_id, v_owner FROM directory.identifier
    WHERE project_id = v_project AND kind = v_kind AND value_norm = a->>'value' AND valid_to IS NULL
    FOR UPDATE;
    v_known := FOUND;
    IF v_known AND v_owner <> v_entity THEN
        INSERT INTO directory.decision (id, project_id, subject_kind, subject_key, caller,
            caller_ref, result_ref, rule)
        VALUES (wrapt_foundation_v1.next_id(), v_project, v_kind, v_id::text, p_who.source,
            v_entity::text, v_owner::text, 'identifier_conflict');
        RETURN jsonb_build_object('Conflict', jsonb_build_object('owner', v_owner));
    END IF;
    IF v_known THEN
        UPDATE directory.identifier SET is_primary = v_primary, match_key = a->>'match_key'
        WHERE id = v_id AND (is_primary, match_key) IS DISTINCT FROM (v_primary, a->>'match_key')
          AND NOT (p_add_only AND EXISTS (SELECT 1 FROM directory.identifier_assertion o
            WHERE o.identifier_id = v_id AND o.source_plugin <> p_who.source AND o.valid_to IS NULL));
    ELSE
        v_id := wrapt_foundation_v1.next_id();
        INSERT INTO directory.identifier (id, project_id, kind, value_norm, match_key, entity_id,
            is_primary)
        VALUES (v_id, v_project, v_kind, a->>'value', a->>'match_key', v_entity, v_primary);
    END IF;
    v_said := directory_api_v1._support_identifier(p_who, v_id, v_project, a->>'method',
        (a->>'confidence')::real, a->'evidence', a->>'data_class');
    IF v_said <> 'same' THEN
        PERFORM directory_api_v1._restated(p_who, v_entity);
    END IF;
    IF v_said = 'new' AND p_who.emit THEN
        v_about := directory_api_v1._about(v_entity);
        PERFORM directory_api_v1._push(p_who, 'directory.identifier.asserted', v_about,
            jsonb_build_object('identifier_id', v_id, 'entity_id', v_entity,
                'entity_ref', v_about.reference, 'kind', v_kind, 'method', a->>'method',
                'outcome', CASE WHEN v_known THEN 'supported' ELSE 'added' END), v_entity);
    END IF;
    PERFORM directory_api_v1._add_source(p_who, v_entity);
    RETURN CASE WHEN v_known THEN '"Supported"' ELSE '"Added"' END::jsonb;
END
$$;

-- Ends the plugin's statement of a value. The value stays while another plugin states it.
CREATE FUNCTION directory_api_v1._retract_identifier(
    p_who directory_api_v1.writer, p_project uuid, p_kind text, p_value text
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_id uuid;
    v_entity uuid;
    v_had boolean;
    v_left boolean;
    v_about directory_api_v1.about;
BEGIN
    SELECT id, entity_id INTO v_id, v_entity FROM directory.identifier
    WHERE project_id = p_project AND kind = p_kind AND value_norm = p_value AND valid_to IS NULL
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    UPDATE directory.identifier_assertion SET valid_to = now()
    WHERE identifier_id = v_id AND source_plugin = p_who.source AND valid_to IS NULL;
    v_had := FOUND;
    v_left := EXISTS (SELECT 1 FROM directory.identifier_assertion
        WHERE identifier_id = v_id AND valid_to IS NULL);
    IF NOT v_left THEN
        UPDATE directory.identifier SET valid_to = now() WHERE id = v_id;
    END IF;
    IF v_had THEN
        PERFORM directory_api_v1._restated(p_who, v_entity);
        IF p_who.emit THEN
            v_about := directory_api_v1._about(v_entity);
            PERFORM directory_api_v1._push(p_who, 'directory.identifier.retracted', v_about,
                jsonb_build_object('identifier_id', v_id, 'entity_id', v_entity,
                    'entity_ref', v_about.reference, 'kind', p_kind, 'closed', NOT v_left), v_entity);
        END IF;
    END IF;
END
$$;

-- States a relation between two entities (`AssertRelation`). A plugin that has one of them in its
-- own trash, while another plugin keeps it, says nothing about it until it restores it.
CREATE FUNCTION directory_api_v1._assert_relation(p_who directory_api_v1.writer, a jsonb)
RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_project uuid := (a->>'project_id')::uuid;
    v_kind text := a->>'kind';
    v_from uuid := (a->>'from_id')::uuid;
    v_to uuid := (a->>'to_id')::uuid;
    v_since timestamptz := (a->>'valid_from')::timestamptz;
    v_id uuid;
    v_said text;
BEGIN
    PERFORM directory_api_v1._hold(v_from, v_to);
    IF EXISTS (SELECT 1 FROM directory.organization WHERE id IN (v_from, v_to)
        AND p_who.source = ANY(trashed_by) AND NOT (p_who.source = ANY(sources))) THEN
        RETURN;
    END IF;
    SELECT id INTO v_id FROM directory.relation
    WHERE project_id = v_project AND kind = v_kind AND from_id = v_from AND to_id = v_to
      AND valid_to IS NULL FOR UPDATE;
    IF NOT FOUND THEN
        v_id := wrapt_foundation_v1.next_id();
        INSERT INTO directory.relation (id, project_id, kind, from_id, to_id, valid_from)
        VALUES (v_id, v_project, v_kind, v_from, v_to, COALESCE(v_since, now()));
    END IF;
    v_said := directory_api_v1._support_relation(p_who, v_id, v_project, a->>'method',
        (a->>'confidence')::real, a->'evidence', a->>'data_class', v_since);
    IF v_said <> 'same' THEN
        PERFORM directory_api_v1._restated(p_who, v_from, v_to);
    END IF;
    IF v_said = 'new' AND p_who.emit THEN
        PERFORM directory_api_v1._push(p_who, 'directory.relation.asserted',
            directory_api_v1._about(v_from),
            jsonb_build_object('relation_id', v_id, 'kind', v_kind, 'from_id', v_from,
                'to_id', v_to, 'method', a->>'method'), v_from, v_to);
    END IF;
    PERFORM directory_api_v1._add_source(p_who, v_from);
    PERFORM directory_api_v1._add_source(p_who, v_to);
END
$$;

-- Ends the plugin's statement of a relation, at `p_ended` when no plugin states it any more.
CREATE FUNCTION directory_api_v1._retract_relation(
    p_who directory_api_v1.writer, p_project uuid, p_kind text, p_from uuid, p_to uuid,
    p_ended timestamptz
) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_id uuid;
    v_had boolean;
    v_left boolean;
BEGIN
    SELECT id INTO v_id FROM directory.relation
    WHERE project_id = p_project AND kind = p_kind AND from_id = p_from AND to_id = p_to
      AND valid_to IS NULL FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    UPDATE directory.relation_assertion SET valid_to = now()
    WHERE relation_id = v_id AND source_plugin = p_who.source AND valid_to IS NULL;
    v_had := FOUND;
    v_left := EXISTS (SELECT 1 FROM directory.relation_assertion
        WHERE relation_id = v_id AND valid_to IS NULL);
    IF NOT v_left THEN
        UPDATE directory.relation SET valid_to = COALESCE(p_ended, now()) WHERE id = v_id;
    END IF;
    IF v_had THEN
        PERFORM directory_api_v1._restated(p_who, p_from, p_to);
        IF p_who.emit THEN
            PERFORM directory_api_v1._push(p_who, 'directory.relation.retracted',
                directory_api_v1._about(p_from),
                jsonb_build_object('relation_id', v_id, 'kind', p_kind, 'from_id', p_from,
                    'to_id', p_to, 'closed', NOT v_left), p_from, p_to);
        END IF;
    END IF;
END
$$;

-- Closes the values and relations that no plugin states any more.
CREATE FUNCTION directory_api_v1._close_unsupported() RETURNS void
LANGUAGE sql AS $$
    UPDATE directory.identifier i SET valid_to = now() WHERE i.valid_to IS NULL AND NOT EXISTS
        (SELECT 1 FROM directory.identifier_assertion a WHERE a.identifier_id = i.id AND a.valid_to IS NULL);
    UPDATE directory.relation r SET valid_to = now() WHERE r.valid_to IS NULL AND NOT EXISTS
        (SELECT 1 FROM directory.relation_assertion a WHERE a.relation_id = r.id AND a.valid_to IS NULL);
$$;

-- ---- erasure, deletion and the trash -------------------------------------------------------

-- Erases the values of a person or organization; the row stays as a marker. Returns whether the
-- row changed.
CREATE FUNCTION directory_api_v1._erase_values(p_id uuid) RETURNS boolean
LANGUAGE plpgsql AS $$
DECLARE
    v_person boolean;
    v_organization boolean;
BEGIN
    PERFORM directory_api_v1._hold_alone(p_id);
    UPDATE directory.person SET status = 'erased', display_name = NULL
    WHERE id = p_id AND (status <> 'erased' OR display_name IS NOT NULL);
    v_person := FOUND;
    UPDATE directory.organization SET status = 'erased', name = '[erased]', website = NULL
    WHERE id = p_id AND (status <> 'erased' OR name <> '[erased]' OR website IS NOT NULL);
    v_organization := FOUND;
    DELETE FROM directory.identifier WHERE entity_id = p_id;
    DELETE FROM directory.attribute WHERE entity_id = p_id;
    -- A merge record holds the values of both rows.
    UPDATE directory.merge_record SET snapshot = '{"redacted": true}', moved = '{}', choices = '{}'
    WHERE (from_id = p_id OR into_id = p_id) AND snapshot <> '{"redacted": true}';
    RETURN v_person OR v_organization;
END
$$;

-- Deletes entities with everything that hangs on them. The entities at the other end of their
-- relations are touched: less is stated about them now.
CREATE FUNCTION directory_api_v1._delete_entity_rows(p_ids uuid[]) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_ends uuid[];
BEGIN
    PERFORM directory_api_v1._hold_alone(VARIADIC p_ids);
    WITH gone AS (DELETE FROM directory.relation WHERE from_id = ANY(p_ids) OR to_id = ANY(p_ids)
        RETURNING from_id, to_id)
    SELECT array_agg(DISTINCT e.id) INTO v_ends FROM gone g
    CROSS JOIN LATERAL (VALUES (g.from_id), (g.to_id)) e(id) WHERE NOT (e.id = ANY(p_ids));
    PERFORM directory_api_v1._touch(VARIADIC COALESCE(v_ends, '{}'));
    DELETE FROM directory.identifier WHERE entity_id = ANY(p_ids);
    DELETE FROM directory.attribute WHERE entity_id = ANY(p_ids);
    DELETE FROM directory.merge_record WHERE from_id = ANY(p_ids) OR into_id = ANY(p_ids);
    UPDATE directory.person SET merged_into = NULL WHERE merged_into = ANY(p_ids);
    UPDATE directory.organization SET merged_into = NULL WHERE merged_into = ANY(p_ids);
    DELETE FROM directory.person WHERE id = ANY(p_ids);
    DELETE FROM directory.organization WHERE id = ANY(p_ids);
    DELETE FROM directory.account WHERE id = ANY(p_ids);
END
$$;

-- Brings an organization that stands in the trash back for the plugins that still state it. One
-- that the CRM has in its own trash stays there: the CRM is the only plugin that restores one.
CREATE FUNCTION directory_api_v1._revive(p_who directory_api_v1.writer, p_id uuid) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE directory.organization SET status = 'active', deleted_at = NULL, updated_at = now()
    WHERE id = p_id AND status = 'trashed' AND cardinality(sources) > 0 AND NOT ('crm' = ANY(sources));
    IF NOT FOUND THEN
        RETURN;
    END IF;
    IF p_who.graph THEN
        PERFORM directory_api_v1._graph_set_state(p_who, p_id, '{archived,deleted}', 'active');
    END IF;
    PERFORM directory_api_v1._push_updated(p_who, 'organization', p_id);
END
$$;

-- Ends everything the plugin says about an entity that another plugin states too. Each statement
-- ends in the ordinary way, so its event is sent.
CREATE FUNCTION directory_api_v1._release(p_who directory_api_v1.writer, p_id uuid) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    s text := p_who.source;
    i record;
    r record;
BEGIN
    PERFORM directory_api_v1._touch(p_id);
    -- An identifier of a kind a plugin declares has a dot in its name and ends with the last
    -- statement of the plugin below.
    FOR i IN SELECT d.project_id, d.kind, d.value_norm FROM directory.identifier d
        JOIN directory.identifier_assertion a ON a.identifier_id = d.id
        WHERE d.entity_id = p_id AND a.source_plugin = s AND a.valid_to IS NULL
          AND d.kind IN ('email', 'domain') ORDER BY d.id
    LOOP
        PERFORM directory_api_v1._retract_identifier(p_who, i.project_id, i.kind, i.value_norm);
    END LOOP;
    FOR r IN SELECT d.project_id, d.kind, d.from_id, d.to_id FROM directory.relation d
        JOIN directory.relation_assertion a ON a.relation_id = d.id
        WHERE (d.from_id = p_id OR d.to_id = p_id) AND a.source_plugin = s AND a.valid_to IS NULL
        ORDER BY d.id
    LOOP
        PERFORM directory_api_v1._restated(p_who, r.from_id, r.to_id);
        PERFORM directory_api_v1._retract_relation(p_who, r.project_id, r.kind, r.from_id, r.to_id, NULL);
    END LOOP;
    UPDATE directory.identifier_assertion a SET valid_to = now() FROM directory.identifier d
    WHERE a.identifier_id = d.id AND d.entity_id = p_id AND a.source_plugin = s AND a.valid_to IS NULL;
    UPDATE directory.relation_assertion a SET valid_to = now() FROM directory.relation d
    WHERE a.relation_id = d.id AND (d.from_id = p_id OR d.to_id = p_id) AND a.source_plugin = s
      AND a.valid_to IS NULL;
    UPDATE directory.attribute SET valid_to = now()
    WHERE entity_id = p_id AND source_plugin = s AND valid_to IS NULL;
    PERFORM directory_api_v1._close_unsupported();
    UPDATE directory.person SET sources = array_remove(sources, s) WHERE id = p_id;
    UPDATE directory.organization SET sources = array_remove(sources, s) WHERE id = p_id;
    UPDATE directory.account SET sources = array_remove(sources, s) WHERE id = p_id;
END
$$;

-- A merge record's JSON without the plugin among the sources at `p_path`.
CREATE FUNCTION directory_api_v1._without_source(p_doc jsonb, p_path text[], p_source text)
RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE WHEN jsonb_typeof(p_doc #> p_path) = 'array' THEN jsonb_set(p_doc, p_path, (
        SELECT COALESCE(jsonb_agg(t.v ORDER BY t.o), '[]')
        FROM jsonb_array_elements(p_doc #> p_path) WITH ORDINALITY t(v, o)
        WHERE t.v <> to_jsonb(p_source))) ELSE p_doc END
$$;

-- Deletes what the plugin states: at its uninstall with its data. An entity left without a
-- source goes with it, in the graph too. An organization that another plugin has in its own
-- trash goes to that trash.
CREATE FUNCTION directory_api_v1._purge_source(p_who directory_api_v1.writer) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    s text := p_who.source;
    m record;
    v_snapshot jsonb;
    v_moved jsonb;
    v_gone uuid[] := '{}';
    v_held uuid[];
    v_handed uuid[];
    v_changed jsonb;
    v_id uuid;
BEGIN
    -- The switches of its creation sources go first: this waits for the creations that read one
    -- as on, and one that starts later finds its source off.
    DELETE FROM directory.creation_source WHERE split_part(id, '.', 1) = s;
    DELETE FROM directory.creation_backfill WHERE split_part(source, '.', 1) = s;
    DELETE FROM directory.identifier_assertion WHERE source_plugin = s;
    DELETE FROM directory.relation_assertion WHERE source_plugin = s;
    DELETE FROM directory.attribute WHERE source_plugin = s;
    DELETE FROM directory.decision WHERE caller = s;
    PERFORM directory_api_v1._close_unsupported();
    IF s = 'crm' THEN
        -- The CRM made the match overrides by hand, and they can name addresses. The domain rules
        -- hold no personal data and stay, for every plugin that creates people.
        DELETE FROM directory.match_override;
        UPDATE directory.sync_state SET rules_copied_at = NULL;
    END IF;
    DELETE FROM directory.identifier i WHERE NOT EXISTS
        (SELECT 1 FROM directory.identifier_assertion a WHERE a.identifier_id = i.id);
    DELETE FROM directory.relation r WHERE NOT EXISTS
        (SELECT 1 FROM directory.relation_assertion a WHERE a.relation_id = r.id);
    -- The record of a merge keeps the sources of both rows for an undo, which must not bring the
    -- plugin back.
    FOR m IN SELECT id, snapshot, moved FROM directory.merge_record
        WHERE snapshot::text LIKE '%' || s || '%' OR moved::text LIKE '%' || s || '%'
        ORDER BY id FOR UPDATE
    LOOP
        v_snapshot := directory_api_v1._without_source(directory_api_v1._without_source(m.snapshot,
            '{from,entity,sources}', s), '{into,entity,sources}', s);
        v_moved := directory_api_v1._without_source(m.moved, '{into_sources_before}', s);
        UPDATE directory.merge_record SET snapshot = v_snapshot, moved = v_moved
        WHERE id = m.id AND (v_snapshot, v_moved) IS DISTINCT FROM (m.snapshot, m.moved);
    END LOOP;

    WITH held AS (UPDATE directory.organization SET trashed_by = array_remove(trashed_by, s)
        WHERE s = ANY(trashed_by) RETURNING id, sources)
    SELECT COALESCE(array_agg(id), '{}'), COALESCE(array_agg(id) FILTER (WHERE sources = '{}'), '{}')
        INTO v_held, v_gone FROM held;
    WITH handed AS (UPDATE directory.organization SET status = 'trashed', deleted_at = now(),
            updated_at = now(), sources = trashed_by, trashed_by = '{}'
        WHERE sources = ARRAY[s] AND trashed_by <> '{}' AND status IN ('active', 'hidden')
        RETURNING id)
    SELECT COALESCE(array_agg(id ORDER BY id), '{}') INTO v_handed FROM handed;
    WITH p AS (UPDATE directory.person SET sources = array_remove(sources, s)
        WHERE s = ANY(sources) RETURNING id, sources),
    o AS (UPDATE directory.organization SET sources = array_remove(sources, s)
        WHERE s = ANY(sources) RETURNING id, sources),
    a AS (UPDATE directory.account SET sources = array_remove(sources, s)
        WHERE s = ANY(sources) RETURNING id, sources)
    SELECT COALESCE(jsonb_agg(jsonb_build_object('id', x.id, 'gone', x.sources = '{}') ORDER BY x.id), '[]')
        INTO v_changed FROM (SELECT * FROM p UNION ALL SELECT * FROM o UNION ALL SELECT * FROM a) x;
    v_gone := ARRAY(SELECT unnest(v_gone) UNION
        SELECT (c->>'id')::uuid FROM jsonb_array_elements(v_changed) c WHERE (c->>'gone')::boolean
        ORDER BY 1);
    v_held := v_held || ARRAY(
        SELECT (c->>'id')::uuid FROM jsonb_array_elements(v_changed) c WHERE NOT (c->>'gone')::boolean);
    PERFORM directory_api_v1._touch(VARIADIC v_handed
        || ARRAY(SELECT (c->>'id')::uuid FROM jsonb_array_elements(v_changed) c));
    IF p_who.graph THEN
        FOREACH v_id IN ARRAY v_handed LOOP
            PERFORM directory_api_v1._graph_set_state(p_who, v_id, '{active,archived}', 'deleted');
        END LOOP;
        FOREACH v_id IN ARRAY v_gone LOOP
            PERFORM directory_api_v1._graph_set_state(p_who, v_id, '{active,archived}', 'deleted');
            PERFORM directory_api_v1._graph_set_state(p_who, v_id, '{deleted}', 'purged');
        END LOOP;
    END IF;
    -- What stands in the trash although another plugin states it comes back for that plugin.
    FOR v_id IN SELECT id FROM directory.organization WHERE id = ANY(v_held) AND status = 'trashed'
        ORDER BY id
    LOOP
        PERFORM directory_api_v1._revive(p_who, v_id);
    END LOOP;
    IF v_gone <> '{}' THEN
        PERFORM directory_api_v1._crm_delete_unadopted(v_gone);
        PERFORM directory_api_v1._delete_entity_rows(v_gone);
    END IF;
END
$$;

-- ---- merges --------------------------------------------------------------------------------

-- Closes the statements of one identifier or relation and opens copies on another, for every
-- plugin that has none there yet. Returns what it did, for the record of the merge.
CREATE FUNCTION directory_api_v1._move_assertions(p_table text, p_column text, p_old uuid, p_new uuid)
RETURNS jsonb
LANGUAGE plpgsql AS $$
DECLARE
    v_id uuid;
    v_source text;
    v_has boolean;
    v_opened uuid;
    v_map jsonb := '[]';
BEGIN
    FOR v_id, v_source IN EXECUTE format('SELECT id, source_plugin FROM directory.%I WHERE %I = $1
        AND valid_to IS NULL ORDER BY id FOR UPDATE', p_table, p_column) USING p_old
    LOOP
        EXECUTE format('UPDATE directory.%I SET valid_to = now() WHERE id = $1', p_table) USING v_id;
        EXECUTE format('SELECT EXISTS (SELECT 1 FROM directory.%I WHERE %I = $1
            AND source_plugin = $2 AND valid_to IS NULL)', p_table, p_column)
            INTO v_has USING p_new, v_source;
        v_opened := NULL;
        IF NOT v_has THEN
            v_opened := wrapt_foundation_v1.next_id();
            EXECUTE format('INSERT INTO directory.%I (id, %I, project_id, source_plugin, method,
                    confidence, evidence, asserted_by, data_class)
                SELECT $1, $2, project_id, source_plugin, method, confidence, evidence, asserted_by,
                    data_class FROM directory.%I WHERE id = $3', p_table, p_column, p_table)
                USING v_opened, p_new, v_id;
        END IF;
        v_map := v_map || jsonb_build_object('table', p_table, 'closed', v_id, 'opened', v_opened);
    END LOOP;
    RETURN v_map;
END
$$;

-- One entity as the record of a merge keeps it. An identifier of a plugin's own kind is left out.
CREATE FUNCTION directory_api_v1._merge_snapshot(p_table text, p_id uuid) RETURNS jsonb
LANGUAGE plpgsql AS $$
DECLARE
    v_entity jsonb;
BEGIN
    EXECUTE format('SELECT to_jsonb(e) FROM directory.%I e WHERE id = $1', p_table)
        INTO STRICT v_entity USING p_id;
    RETURN jsonb_build_object('entity', v_entity,
        'identifiers', (SELECT COALESCE(jsonb_agg(jsonb_build_object('id', id, 'kind', kind,
                'value_norm', value_norm, 'match_key', match_key, 'is_primary', is_primary)
                ORDER BY id), '[]')
            FROM directory.identifier WHERE entity_id = p_id AND valid_to IS NULL AND kind NOT LIKE '%.%'),
        'relations', (SELECT COALESCE(jsonb_agg(jsonb_build_object('id', id, 'kind', kind,
                'from_id', from_id, 'to_id', to_id) ORDER BY id), '[]')
            FROM directory.relation WHERE (from_id = p_id OR to_id = p_id) AND valid_to IS NULL));
END
$$;

-- Both ends of a merge or of its undo, locked in the order of their ids. An organization that a
-- plugin has in its own trash counts as trashed: the plugin could restore the end that went.
CREATE FUNCTION directory_api_v1._merge_ends(p_table text, p_ids uuid[]) RETURNS TABLE (
    id uuid, project_id uuid, status text, visibility text, principals uuid[], data_class text)
LANGUAGE plpgsql AS $$
BEGIN
    IF p_table = 'person' THEN
        RETURN QUERY SELECT p.id, p.project_id, p.status, p.visibility, p.acl_principals, p.data_class
            FROM directory.person p WHERE p.id = ANY(p_ids) ORDER BY p.id FOR UPDATE;
    ELSE
        RETURN QUERY SELECT o.id, o.project_id, CASE WHEN o.status IN ('active', 'hidden')
                AND NOT (o.trashed_by <@ o.sources) THEN 'trashed' ELSE o.status END,
                o.visibility, o.acl_principals, o.data_class
            FROM directory.organization o WHERE o.id = ANY(p_ids) ORDER BY o.id FOR UPDATE;
    END IF;
END
$$;

-- Merges one entity into another (`MergeEntities`): its addresses, relations and fields move, the
-- two graph rows merge, the loser stays as a marker, and the record holds what an undo needs.
-- Answers as `MergeDone`, or with the refusal.
CREATE FUNCTION directory_api_v1._merge(
    p_who directory_api_v1.writer, p_kind text, p_loser uuid, p_survivor uuid, p_record uuid,
    p_choices jsonb
) RETURNS jsonb
LANGUAGE plpgsql AS $$
DECLARE
    v_choices jsonb := COALESCE(NULLIF(p_choices->'directory', 'null'), '{}');
    v_name_column text := CASE p_kind WHEN 'person' THEN 'display_name' ELSE 'name' END;
    v_undo_days constant int := 90;
    l record;
    s record;
    v_before_loser jsonb;
    v_before_survivor jsonb;
    i directory.identifier;
    r directory.relation;
    v_new uuid;
    v_from uuid;
    v_to uuid;
    v_reused boolean;
    v_moved_assertions jsonb;
    v_assertions jsonb := '[]';
    v_assertion_map jsonb := '[]';
    v_identifier_map jsonb := '[]';
    v_relation_map jsonb := '[]';
    v_identifier_assertions int;
    v_primary uuid;
    v_keys text[];
    v_opened text[];
    v_demoted jsonb := '[]';
    v_ends uuid[];
    v_trail jsonb;
    v_from_after bigint;
    v_into_after bigint;
    v_loser_about directory_api_v1.about;
    v_about directory_api_v1.about;
BEGIN
    IF p_loser = p_survivor THEN
        RETURN directory_api_v1._error('invalid', 'an entity cannot be merged into itself');
    END IF;
    IF p_who.actor_id IS NULL THEN
        RETURN directory_api_v1._error('invalid', 'a merge needs an actor');
    END IF;
    SELECT e.* INTO l FROM directory_api_v1._merge_ends(p_kind, ARRAY[p_loser, p_survivor]) e
        WHERE e.id = p_loser;
    IF NOT FOUND THEN
        RETURN directory_api_v1._error('not_found');
    END IF;
    SELECT e.* INTO s FROM directory_api_v1._merge_ends(p_kind, ARRAY[p_survivor]) e;
    IF NOT FOUND THEN
        RETURN directory_api_v1._error('not_found');
    END IF;
    IF l.status NOT IN ('active', 'hidden') OR s.status NOT IN ('active', 'hidden') THEN
        RETURN directory_api_v1._error('refused', 'status');
    END IF;
    IF l.project_id <> s.project_id THEN
        RETURN directory_api_v1._error('refused', 'project');
    END IF;
    IF l.visibility <> s.visibility OR l.data_class IS DISTINCT FROM s.data_class
        OR ARRAY(SELECT p FROM unnest(l.principals) p ORDER BY p)
           <> ARRAY(SELECT p FROM unnest(s.principals) p ORDER BY p) THEN
        RETURN directory_api_v1._error('refused', 'acl_mismatch');
    END IF;
    v_before_loser := directory_api_v1._merge_snapshot(p_kind, p_loser);
    v_before_survivor := directory_api_v1._merge_snapshot(p_kind, p_survivor);

    FOR i IN SELECT * FROM directory.identifier WHERE entity_id = p_loser AND valid_to IS NULL
        ORDER BY id FOR UPDATE
    LOOP
        UPDATE directory.identifier SET valid_to = now() WHERE id = i.id;
        v_new := wrapt_foundation_v1.next_id();
        INSERT INTO directory.identifier (id, project_id, kind, value_norm, match_key, value_hmac,
            entity_id, is_primary)
        VALUES (v_new, i.project_id, i.kind, i.value_norm, i.match_key, i.value_hmac, p_survivor,
            i.is_primary AND NOT EXISTS (SELECT 1 FROM directory.identifier WHERE entity_id = p_survivor
                AND kind = i.kind AND is_primary AND valid_to IS NULL));
        v_identifier_map := v_identifier_map || jsonb_build_object('from', i.id, 'to', v_new);
        IF i.kind = 'email' AND i.is_primary AND v_primary IS NULL THEN
            v_primary := v_new;
        END IF;
        v_assertion_map := v_assertion_map || directory_api_v1._move_assertions(
            'identifier_assertion', 'identifier_id', i.id, v_new);
    END LOOP;
    SELECT COALESCE(jsonb_agg(m->'closed' ORDER BY o), '[]') INTO v_assertions
    FROM jsonb_array_elements(v_assertion_map) WITH ORDINALITY t(m, o);
    v_identifier_assertions := jsonb_array_length(v_assertions);

    FOR r IN SELECT * FROM directory.relation WHERE (from_id = p_loser OR to_id = p_loser)
        AND valid_to IS NULL ORDER BY id FOR UPDATE
    LOOP
        v_from := CASE WHEN r.from_id = p_loser THEN p_survivor ELSE r.from_id END;
        v_to := CASE WHEN r.to_id = p_loser THEN p_survivor ELSE r.to_id END;
        UPDATE directory.relation SET valid_to = now() WHERE id = r.id;
        IF v_from = v_to THEN
            -- The two entities were related to each other: nothing is left of it.
            WITH closed AS (UPDATE directory.relation_assertion SET valid_to = now()
                WHERE relation_id = r.id AND valid_to IS NULL RETURNING id)
            SELECT v_assertion_map || COALESCE(jsonb_agg(jsonb_build_object('table',
                    'relation_assertion', 'closed', c.id, 'opened', NULL) ORDER BY c.id), '[]')
                INTO v_assertion_map FROM closed c;
            v_relation_map := v_relation_map
                || jsonb_build_object('from', r.id, 'to', NULL, 'reused', false);
            CONTINUE;
        END IF;
        SELECT id INTO v_new FROM directory.relation WHERE project_id = r.project_id
            AND kind = r.kind AND from_id = v_from AND to_id = v_to AND valid_to IS NULL;
        v_reused := FOUND;
        IF NOT v_reused THEN
            v_new := wrapt_foundation_v1.next_id();
            INSERT INTO directory.relation (id, project_id, kind, from_id, to_id)
            VALUES (v_new, r.project_id, r.kind, v_from, v_to);
        END IF;
        v_relation_map := v_relation_map
            || jsonb_build_object('from', r.id, 'to', v_new, 'reused', v_reused);
        v_moved_assertions := directory_api_v1._move_assertions(
            'relation_assertion', 'relation_id', r.id, v_new);
        v_assertion_map := v_assertion_map || v_moved_assertions;
        SELECT v_assertions || COALESCE(jsonb_agg(m->'closed' ORDER BY o), '[]') INTO v_assertions
        FROM jsonb_array_elements(v_moved_assertions) WITH ORDINALITY t(m, o);
    END LOOP;

    -- A field moves unless the survivor has a current one with the same key.
    WITH closed AS (UPDATE directory.attribute SET valid_to = now()
        WHERE entity_id = p_loser AND valid_to IS NULL RETURNING key)
    SELECT COALESCE(array_agg(key ORDER BY key), '{}') INTO v_keys FROM closed;
    WITH opened AS (
        INSERT INTO directory.attribute AS t (entity_id, key, project_id, value, source_plugin,
            method, confidence, evidence, asserted_by, data_class)
        SELECT p_survivor, key, project_id, value, source_plugin, method, confidence, evidence,
            asserted_by, data_class
        FROM directory.attribute WHERE entity_id = p_loser AND key = ANY(v_keys)
        ON CONFLICT (entity_id, key) DO UPDATE SET project_id = EXCLUDED.project_id,
            value = EXCLUDED.value, source_plugin = EXCLUDED.source_plugin, method = EXCLUDED.method,
            confidence = EXCLUDED.confidence, evidence = EXCLUDED.evidence,
            asserted_by = EXCLUDED.asserted_by, data_class = EXCLUDED.data_class,
            valid_from = now(), valid_to = NULL
        WHERE t.valid_to IS NOT NULL RETURNING key)
    SELECT COALESCE(array_agg(key), '{}') INTO v_opened FROM opened;

    IF p_kind = 'person' AND v_choices->>'primary_email' = 'from' AND v_primary IS NOT NULL THEN
        WITH demoted AS (UPDATE directory.identifier SET is_primary = false
            WHERE entity_id = p_survivor AND kind = 'email' AND is_primary AND valid_to IS NULL
              AND id <> v_primary RETURNING id)
        SELECT COALESCE(jsonb_agg(d.id ORDER BY d.id), '[]') INTO v_demoted FROM demoted d;
        UPDATE directory.identifier SET is_primary = true WHERE id = v_primary;
    END IF;

    -- Earlier markers point at the survivor now.
    EXECUTE format('UPDATE directory.%I SET merged_into = $2 WHERE merged_into = $1', p_kind)
        USING p_loser, p_survivor;
    SELECT array_agg(e.id) INTO v_ends FROM jsonb_array_elements(v_relation_map) m
    JOIN directory.relation d ON d.id = (m->>'from')::uuid
    CROSS JOIN LATERAL (VALUES (d.from_id), (d.to_id)) e(id);
    PERFORM directory_api_v1._touch(VARIADIC p_survivor || COALESCE(v_ends, '{}'));
    v_trail := wrapt_foundation_v1.entity_merge('directory', p_loser, p_survivor,
        directory_api_v1._origin(p_who)) - 'derived';

    EXECUTE format('UPDATE directory.%I SET status = ''merged'', merged_into = $2,
            version = version + 1, updated_at = now(), updated_by = $3, updated_via = $4 %s
        WHERE id = $1 RETURNING version', p_kind,
        CASE p_kind WHEN 'person' THEN ', display_name = NULL' ELSE '' END)
        INTO v_from_after USING p_loser, p_survivor, p_who.actor_id, p_who.actor;
    EXECUTE format('UPDATE directory.%1$I SET version = version + 1, updated_at = now(),
            updated_by = $2, updated_via = $3, sources = (
                SELECT COALESCE(array_agg(DISTINCT x ORDER BY x), ''{}'')
                FROM unnest(sources || (SELECT sources FROM directory.%1$I WHERE id = $4)) x),
            %2$I = COALESCE($5, %2$I)
        WHERE id = $1 RETURNING version', p_kind, v_name_column)
        INTO v_into_after USING p_survivor, p_who.actor_id, p_who.actor, p_loser,
            CASE WHEN v_choices->>v_name_column = 'from'
                THEN v_before_loser->'entity'->>v_name_column END;

    -- Ids, sources and versions only: an erasure redacts the snapshot and empties the rest.
    INSERT INTO directory.merge_record (id, project_id, entity, from_id, into_id, snapshot, moved,
        choices, actor, at, undo_until)
    VALUES (p_record, l.project_id, p_kind, p_loser, p_survivor,
        jsonb_build_object('from', v_before_loser, 'into', v_before_survivor),
        jsonb_build_object('format', 2, 'graph', v_trail,
            'identifiers', jsonb_array_length(v_identifier_map),
            'relations', jsonb_array_length(v_relation_map),
            'attributes', cardinality(v_keys),
            'identifier_assertions', v_identifier_assertions,
            'assertions', v_assertions, 'identifier_map', v_identifier_map,
            'assertion_map', v_assertion_map, 'relation_map', v_relation_map,
            'attribute_map', (SELECT COALESCE(jsonb_agg(jsonb_build_object('key', k,
                'opened', k = ANY(v_opened)) ORDER BY k), '[]') FROM unnest(v_keys) k),
            'primary_demoted', v_demoted,
            'versions', jsonb_build_object('from_after', v_from_after, 'into_after', v_into_after),
            'into_sources_before', v_before_survivor->'entity'->'sources'),
        p_choices, p_who.actor_id, now(), now() + make_interval(days => v_undo_days));

    v_loser_about := directory_api_v1._about(p_loser);
    v_about := directory_api_v1._about(p_survivor);
    PERFORM directory_api_v1._push(p_who, 'directory.' || p_kind || '.merged', v_about,
        jsonb_build_object('from_id', p_loser, 'from_ref', v_loser_about.reference,
            'into_id', p_survivor, 'into_ref', v_about.reference, 'merge_record_id', p_record),
        p_loser, p_survivor);
    RETURN directory_api_v1._ok(jsonb_build_object('merge_record', p_record,
        'loser_ref', v_loser_about.reference, 'survivor_ref', v_about.reference));
END
$$;

-- ---- records of creation sources -----------------------------------------------------------

-- A record that a plugin's creation source made stops being one: it is an ordinary record now.
CREATE FUNCTION directory_api_v1._take_over(p_who directory_api_v1.writer, p_id uuid) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    v_kind text := 'person';
    v_visibility text;
    v_principals uuid[];
BEGIN
    UPDATE directory.person SET creation_source = NULL, data_class = NULL, updated_at = now()
    WHERE id = p_id AND creation_source IS NOT NULL
    RETURNING visibility, acl_principals INTO v_visibility, v_principals;
    IF NOT FOUND THEN
        v_kind := 'organization';
        UPDATE directory.organization SET creation_source = NULL, data_class = NULL, updated_at = now()
        WHERE id = p_id AND creation_source IS NOT NULL
        RETURNING visibility, acl_principals INTO v_visibility, v_principals;
        IF NOT FOUND THEN
            RETURN;
        END IF;
    END IF;
    PERFORM directory_api_v1._touch(p_id);
    PERFORM directory_api_v1._graph_set(p_who, p_id, jsonb_build_object('acl',
        jsonb_build_object('visibility', v_visibility, 'principals', to_jsonb(v_principals))));
    PERFORM directory_api_v1._push_updated(p_who, v_kind, p_id);
END
$$;

-- ---- rules ---------------------------------------------------------------------------------

CREATE FUNCTION directory_api_v1._upsert_domain_rule(p_rule jsonb) RETURNS void
LANGUAGE sql AS $$
    INSERT INTO directory.domain_rule (pattern, project_id, kind, source, created_at, created_by)
    VALUES (p_rule->>'pattern', (p_rule->>'project_id')::uuid, p_rule->>'kind', p_rule->>'source',
        (p_rule->>'created_at')::timestamptz, (p_rule->>'created_by')::uuid)
    ON CONFLICT (pattern) DO UPDATE SET project_id = EXCLUDED.project_id, kind = EXCLUDED.kind,
        source = EXCLUDED.source, created_at = EXCLUDED.created_at, created_by = EXCLUDED.created_by
$$;

-- A subject has one override in a project: a row of another id for it makes way.
CREATE FUNCTION directory_api_v1._upsert_match_override(p_row jsonb) RETURNS void
LANGUAGE sql AS $$
    DELETE FROM directory.match_override WHERE project_id = (p_row->>'project_id')::uuid
        AND subject_kind = p_row->>'subject_kind' AND subject_key = p_row->>'subject_key'
        AND id <> (p_row->>'id')::uuid;
    INSERT INTO directory.match_override (id, project_id, subject_kind, subject_key, target_ref,
        created_by, created_at)
    VALUES ((p_row->>'id')::uuid, (p_row->>'project_id')::uuid, p_row->>'subject_kind',
        p_row->>'subject_key', p_row->>'target_ref', (p_row->>'created_by')::uuid,
        (p_row->>'created_at')::timestamptz)
    ON CONFLICT (id) DO UPDATE SET project_id = EXCLUDED.project_id,
        subject_kind = EXCLUDED.subject_kind, subject_key = EXCLUDED.subject_key,
        target_ref = EXCLUDED.target_ref, created_by = EXCLUDED.created_by,
        created_at = EXCLUDED.created_at;
$$;

-- The one row that says how far the copy of the CRM is. A purge of the Directory takes it.
CREATE FUNCTION directory_api_v1._seed_sync_state() RETURNS void
LANGUAGE sql AS $$
    INSERT INTO directory.sync_state (id) VALUES (true) ON CONFLICT (id) DO NOTHING
$$;

-- ---- what a plugin calls -------------------------------------------------------------------

-- Registers a `RegisterEntity` with the graph. NULL when its title or its state does not fit.
CREATE FUNCTION directory_api_v1._register(p_entity jsonb) RETURNS bigint
LANGUAGE sql AS $$
    SELECT directory_api_v1._graph_register((p_entity->>'id')::uuid, p_entity->>'kind', t.title,
        p_entity->>'chip_state', (p_entity->>'project_id')::uuid, p_entity->>'visibility',
        directory_api_v1._texts(p_entity->'acl_principals')::uuid[], p_entity->>'data_class')
    FROM (SELECT directory_api_v1._graph_title(p_entity->>'title') AS title) t
    WHERE t.title IS NOT NULL AND (p_entity->>'chip_state' !~ '^[a-z][a-z0-9_]{0,31}$') IS NOT TRUE
$$;

-- Registers a person or an organization with the graph and returns the number of its key.
CREATE FUNCTION directory_api_v1.register_entity(p_cx jsonb, p_entity jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_number bigint;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    v_number := directory_api_v1._register(p_entity);
    IF v_number IS NULL THEN
        RETURN directory_api_v1._error('invalid', 'the graph refused the entity');
    END IF;
    RETURN directory_api_v1._done(v_who, to_jsonb(v_number));
END
$$;

-- `PersonUpsert`.
CREATE FUNCTION directory_api_v1.upsert_person(p_cx jsonb, p_person jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    PERFORM directory_api_v1._upsert_person(v_who, p_person);
    RETURN directory_api_v1._done(v_who);
END
$$;

-- `OrganizationUpsert`.
CREATE FUNCTION directory_api_v1.upsert_organization(p_cx jsonb, p_organization jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    PERFORM directory_api_v1._upsert_organization(v_who, p_organization);
    RETURN directory_api_v1._done(v_who);
END
$$;

-- `AccountUpsert`; returns the account's id.
CREATE FUNCTION directory_api_v1.upsert_account(p_cx jsonb, p_account jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_id uuid;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF COALESCE(p_account->>'namespace', '') = '' OR COALESCE(p_account->>'account_id', '') = '' THEN
        RETURN directory_api_v1._error('invalid', 'an account needs a namespace and an id');
    END IF;
    v_id := directory_api_v1._upsert_account(v_who, p_account);
    RETURN directory_api_v1._done(v_who, to_jsonb(v_id));
END
$$;

-- `AssertIdentifier`; answers as `AssertOutcome`. A plugin with a login of its own does not learn
-- whose the address is when it is taken: the decision names the record to administrators.
CREATE FUNCTION directory_api_v1.assert_identifier(p_cx jsonb, p_identifier jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_refusal text;
    v_outcome jsonb;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    v_refusal := directory_api_v1._address_refusal(v_who.source, jsonb_build_array(p_identifier));
    IF v_refusal IS NOT NULL THEN
        RETURN directory_api_v1._error('invalid', v_refusal);
    END IF;
    IF NOT directory_api_v1._standing_in((p_identifier->>'project_id')::uuid,
        (p_identifier->>'entity_id')::uuid) THEN
        RETURN directory_api_v1._error('not_found');
    END IF;
    v_outcome := directory_api_v1._assert_identifier(v_who, p_identifier, true);
    IF v_outcome ? 'Conflict' AND NOT directory_api_v1._from_server() THEN
        v_outcome := '{"Conflict": {"owner": null}}';
    END IF;
    RETURN directory_api_v1._done(v_who, v_outcome);
END
$$;

CREATE FUNCTION directory_api_v1.retract_identifier(
    p_cx jsonb, p_project uuid, p_kind text, p_value text
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF NOT directory_api_v1._address_kind(p_kind) THEN
        RETURN directory_api_v1._error('invalid', 'only an email address or a domain is stated this way');
    END IF;
    PERFORM directory_api_v1._retract_identifier(v_who, p_project, p_kind, p_value);
    RETURN directory_api_v1._done(v_who);
END
$$;

-- `AssertRelation`.
CREATE FUNCTION directory_api_v1.assert_relation(p_cx jsonb, p_relation jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF NOT directory_api_v1._class_fits(v_who.source, p_relation->>'data_class') THEN
        RETURN directory_api_v1._error('invalid', 'the data class is not one of Wrapt or of the plugin');
    END IF;
    IF NOT directory_api_v1._standing_in((p_relation->>'project_id')::uuid,
        (p_relation->>'from_id')::uuid, (p_relation->>'to_id')::uuid) THEN
        RETURN directory_api_v1._error('not_found');
    END IF;
    PERFORM directory_api_v1._assert_relation(v_who, p_relation);
    RETURN directory_api_v1._done(v_who);
END
$$;

CREATE FUNCTION directory_api_v1.retract_relation(
    p_cx jsonb, p_project uuid, p_kind text, p_from uuid, p_to uuid, p_ended timestamptz
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    PERFORM directory_api_v1._retract_relation(v_who, p_project, p_kind, p_from, p_to, p_ended);
    RETURN directory_api_v1._done(v_who);
END
$$;

-- A relation that ended before the Directory heard of it, unless it knows one between the two.
CREATE FUNCTION directory_api_v1.record_closed_relation(
    p_cx jsonb, p_relation jsonb, p_ended timestamptz
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_id uuid := wrapt_foundation_v1.next_id();
    v_began timestamptz := LEAST((p_relation->>'valid_from')::timestamptz, p_ended);
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF NOT directory_api_v1._class_fits(v_who.source, p_relation->>'data_class') THEN
        RETURN directory_api_v1._error('invalid', 'the data class is not one of Wrapt or of the plugin');
    END IF;
    IF EXISTS (SELECT 1 FROM directory.relation WHERE project_id = (p_relation->>'project_id')::uuid
        AND kind = p_relation->>'kind' AND from_id = (p_relation->>'from_id')::uuid
        AND to_id = (p_relation->>'to_id')::uuid) THEN
        RETURN directory_api_v1._done(v_who);
    END IF;
    INSERT INTO directory.relation (id, project_id, kind, from_id, to_id, valid_from, valid_to)
    VALUES (v_id, (p_relation->>'project_id')::uuid, p_relation->>'kind',
        (p_relation->>'from_id')::uuid, (p_relation->>'to_id')::uuid, v_began, p_ended);
    INSERT INTO directory.relation_assertion (id, relation_id, project_id, source_plugin, method,
        confidence, evidence, asserted_by, data_class, valid_from, valid_to)
    VALUES (wrapt_foundation_v1.next_id(), v_id, (p_relation->>'project_id')::uuid, v_who.source,
        p_relation->>'method', (p_relation->>'confidence')::real, p_relation->'evidence',
        v_who.actor_id, p_relation->>'data_class', v_began, p_ended);
    PERFORM directory_api_v1._add_source(v_who, (p_relation->>'from_id')::uuid);
    PERFORM directory_api_v1._add_source(v_who, (p_relation->>'to_id')::uuid);
    RETURN directory_api_v1._done(v_who);
END
$$;

-- Makes the plugin's identifiers of one kind exactly the list (`AssertIdentifier`).
CREATE FUNCTION directory_api_v1.sync_identifiers(
    p_cx jsonb, p_entity uuid, p_kind text, p_identifiers jsonb
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_refusal text;
    v_item jsonb;
    i record;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF EXISTS (SELECT 1 FROM jsonb_array_elements(p_identifiers) v
        WHERE (v->>'entity_id')::uuid IS DISTINCT FROM p_entity OR v->>'kind' IS DISTINCT FROM p_kind) THEN
        RETURN directory_api_v1._error('invalid', 'every synced value names the same entity and kind');
    END IF;
    v_refusal := directory_api_v1._address_refusal(v_who.source, p_identifiers);
    IF v_refusal IS NOT NULL THEN
        RETURN directory_api_v1._error('invalid', v_refusal);
    END IF;
    FOR v_item IN SELECT v FROM jsonb_array_elements(p_identifiers) v LOOP
        PERFORM directory_api_v1._assert_identifier(v_who, v_item);
    END LOOP;
    FOR i IN SELECT d.project_id, d.value_norm FROM directory.identifier d
        JOIN directory.identifier_assertion a ON a.identifier_id = d.id AND a.valid_to IS NULL
        WHERE d.entity_id = p_entity AND d.kind = p_kind AND d.valid_to IS NULL
          AND a.source_plugin = v_who.source AND NOT (d.value_norm = ANY(ARRAY(
              SELECT v->>'value' FROM jsonb_array_elements(p_identifiers) v)))
        ORDER BY d.id
    LOOP
        PERFORM directory_api_v1._retract_identifier(v_who, i.project_id, p_kind, i.value_norm);
    END LOOP;
    RETURN directory_api_v1._done(v_who);
END
$$;

-- Makes the plugin's relations of one kind from an entity exactly the list (`AssertRelation`).
CREATE FUNCTION directory_api_v1.sync_relations(
    p_cx jsonb, p_from uuid, p_kind text, p_relations jsonb
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_item jsonb;
    r record;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF EXISTS (SELECT 1 FROM jsonb_array_elements(p_relations) v
        WHERE (v->>'from_id')::uuid IS DISTINCT FROM p_from OR v->>'kind' IS DISTINCT FROM p_kind) THEN
        RETURN directory_api_v1._error('invalid',
            'every synced relation names the same source entity and kind');
    END IF;
    IF EXISTS (SELECT 1 FROM jsonb_array_elements(p_relations) v
        WHERE NOT directory_api_v1._class_fits(v_who.source, v->>'data_class')) THEN
        RETURN directory_api_v1._error('invalid', 'the data class is not one of Wrapt or of the plugin');
    END IF;
    FOR v_item IN SELECT v FROM jsonb_array_elements(p_relations) v LOOP
        PERFORM directory_api_v1._assert_relation(v_who, v_item);
    END LOOP;
    FOR r IN SELECT d.project_id, d.to_id FROM directory.relation d
        JOIN directory.relation_assertion a ON a.relation_id = d.id AND a.valid_to IS NULL
        WHERE d.from_id = p_from AND d.kind = p_kind AND d.valid_to IS NULL
          AND a.source_plugin = v_who.source AND NOT (d.to_id = ANY(ARRAY(
              SELECT (v->>'to_id')::uuid FROM jsonb_array_elements(p_relations) v)))
        ORDER BY d.id
    LOOP
        PERFORM directory_api_v1._retract_relation(v_who, r.project_id, p_kind, p_from, r.to_id, NULL);
    END LOOP;
    RETURN directory_api_v1._done(v_who);
END
$$;

-- `MergeEntities`; answers as `MergeDone`. The fence stops the plugins, not an administrator who
-- merges in the Directory itself.
CREATE FUNCTION directory_api_v1.merge(p_cx jsonb, p_merge jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_answer jsonb;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF v_who.source <> 'directory' AND directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    v_answer := directory_api_v1._merge(v_who, p_merge->>'kind', (p_merge->>'loser')::uuid,
        (p_merge->>'survivor')::uuid, (p_merge->>'merge_record')::uuid, p_merge->'choices');
    IF v_answer ? 'ok' THEN
        PERFORM directory_api_v1._settle(v_who);
    END IF;
    RETURN v_answer;
END
$$;

-- Records a merge the CRM made (`MergeMirror`) and nothing else: the status and the redirect of
-- the two entities come with their own upserts.
CREATE FUNCTION directory_api_v1.mirror_merge(p_cx jsonb, p_merge jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    INSERT INTO directory.merge_record (id, project_id, entity, from_id, into_id, snapshot, moved,
        choices, actor, at, undo_until)
    VALUES ((p_merge->>'id')::uuid, (p_merge->>'project_id')::uuid, p_merge->>'entity',
        (p_merge->>'from_id')::uuid, (p_merge->>'into_id')::uuid, p_merge->'snapshot',
        p_merge->'moved', p_merge->'choices', (p_merge->>'actor')::uuid,
        (p_merge->>'at')::timestamptz,
        COALESCE((p_merge->>'undo_until')::timestamptz, now() + interval '90 days'))
    ON CONFLICT (id) DO NOTHING;
    RETURN directory_api_v1._done(v_who);
END
$$;

-- Erases the values of a person or organization; the row stays as a marker.
CREATE FUNCTION directory_api_v1.mark_erased(p_cx jsonb, p_entity uuid) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_about directory_api_v1.about;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._erase_values(p_entity) THEN
        v_about := directory_api_v1._about(p_entity);
        PERFORM directory_api_v1._push(v_who, CASE WHEN v_about.reference LIKE 'C-%'
                THEN 'directory.organization.erased' ELSE 'directory.person.erased' END, v_about,
            jsonb_build_object('id', p_entity, 'ref', v_about.reference), p_entity);
    END IF;
    RETURN directory_api_v1._done(v_who);
END
$$;

-- The plugin deleted an entity for good: what it stated ends, and an entity that no plugin
-- states any more goes with its rows.
CREATE FUNCTION directory_api_v1.purge_entity(p_cx jsonb, p_entity uuid) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_ends uuid[];
    v_gone boolean;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    PERFORM directory_api_v1._touch(p_entity);
    -- The plugin's own trash is over as well.
    UPDATE directory.organization SET trashed_by = array_remove(trashed_by, v_who.source)
    WHERE id = p_entity AND v_who.source = ANY(trashed_by);
    UPDATE directory.identifier_assertion a SET valid_to = now() FROM directory.identifier i
    WHERE a.identifier_id = i.id AND i.entity_id = p_entity AND a.source_plugin = v_who.source
      AND a.valid_to IS NULL;
    WITH ended AS (UPDATE directory.relation_assertion a SET valid_to = now() FROM directory.relation r
        WHERE a.relation_id = r.id AND (r.from_id = p_entity OR r.to_id = p_entity)
          AND a.source_plugin = v_who.source AND a.valid_to IS NULL RETURNING r.from_id, r.to_id)
    SELECT array_agg(e.id) INTO v_ends FROM ended
    CROSS JOIN LATERAL (VALUES (ended.from_id), (ended.to_id)) e(id);
    PERFORM directory_api_v1._restated(v_who, VARIADIC COALESCE(v_ends, '{}'));
    PERFORM directory_api_v1._close_unsupported();
    WITH p AS (UPDATE directory.person SET sources = array_remove(sources, v_who.source)
        WHERE id = p_entity RETURNING sources),
    o AS (UPDATE directory.organization SET sources = array_remove(sources, v_who.source)
        WHERE id = p_entity RETURNING sources),
    a AS (UPDATE directory.account SET sources = array_remove(sources, v_who.source)
        WHERE id = p_entity RETURNING sources)
    SELECT COALESCE(bool_or(x.sources = '{}'), false) INTO v_gone
    FROM (SELECT * FROM p UNION ALL SELECT * FROM o UNION ALL SELECT * FROM a) x;
    IF v_gone THEN
        PERFORM directory_api_v1._delete_entity_rows(ARRAY[p_entity]);
    ELSE
        PERFORM directory_api_v1._revive(v_who, p_entity);
    END IF;
    RETURN directory_api_v1._done(v_who);
END
$$;

-- Deletes everything the plugin stated. It waits for an erasure that runs.
CREATE FUNCTION directory_api_v1.purge_source(p_cx jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    PERFORM pg_advisory_xact_lock_shared(x'43524d5f4d455247'::bigint);
    v_who := directory_api_v1._begin(p_cx);
    PERFORM directory_api_v1._purge_source(v_who);
    RETURN directory_api_v1._done(v_who);
END
$$;

-- The plugin deleted a person (`PersonUpsert`); answers as `TrashOutcome`.
CREATE FUNCTION directory_api_v1.trash_person(p_cx jsonb, p_person jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_id uuid := (p_person->>'id')::uuid;
    v_sources text[];
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    SELECT sources INTO v_sources FROM directory.person WHERE id = v_id FOR NO KEY UPDATE;
    -- Whatever another plugin states keeps the person, also an identifier or a field it added.
    IF EXISTS (SELECT 1 FROM unnest(v_sources) s WHERE s <> v_who.source) THEN
        PERFORM directory_api_v1._release(v_who, v_id);
        RETURN directory_api_v1._done(v_who, '"Kept"');
    END IF;
    PERFORM directory_api_v1._upsert_person(v_who, p_person);
    RETURN directory_api_v1._done(v_who, '"Trashed"');
END
$$;

-- The plugin deleted an organization (`OrganizationUpsert`); answers as `TrashOutcome`.
CREATE FUNCTION directory_api_v1.trash_organization(p_cx jsonb, p_organization jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_id uuid := (p_organization->>'id')::uuid;
    v_sources text[];
    v_released boolean;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    SELECT sources, v_who.source = ANY(trashed_by) INTO v_sources, v_released
    FROM directory.organization WHERE id = v_id FOR NO KEY UPDATE;
    IF v_released AND NOT (v_who.source = ANY(v_sources)) THEN
        -- The plugin's part went when it deleted the organization.
        RETURN directory_api_v1._done(v_who, '"Kept"');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM unnest(v_sources) s WHERE s <> v_who.source) THEN
        PERFORM directory_api_v1._upsert_organization(v_who, p_organization);
        RETURN directory_api_v1._done(v_who, '"Trashed"');
    END IF;
    PERFORM directory_api_v1._release(v_who, v_id);
    UPDATE directory.organization
    SET trashed_by = array_append(array_remove(trashed_by, v_who.source), v_who.source) WHERE id = v_id;
    PERFORM directory_api_v1._revive(v_who, v_id);
    RETURN directory_api_v1._done(v_who, '"Kept"');
END
$$;

-- The ids that a person, organization or account still has.
CREATE FUNCTION directory_api_v1.present_entities(p_cx jsonb, p_ids uuid[]) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    RETURN directory_api_v1._ok((SELECT COALESCE(jsonb_agg(e.id ORDER BY e.id), '[]') FROM (
        SELECT id FROM directory.person WHERE id = ANY(p_ids)
        UNION SELECT id FROM directory.organization WHERE id = ANY(p_ids)
        UNION SELECT id FROM directory.account WHERE id = ANY(p_ids)) e));
END
$$;

-- A page of the entities of a kind that the plugin states (`SourceEntity`).
CREATE FUNCTION directory_api_v1.source_entities_after(
    p_cx jsonb, p_kind text, p_after uuid, p_limit bigint
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    RETURN directory_api_v1._ok((
        SELECT COALESCE(jsonb_agg(jsonb_build_object('id', e.id, 'external_key', e.key) ORDER BY e.id), '[]')
        FROM (SELECT x.id, x.key FROM (
                SELECT id, NULL::text, sources FROM directory.person WHERE p_kind = 'person'
                UNION ALL
                SELECT id, NULL, sources FROM directory.organization WHERE p_kind = 'organization'
                UNION ALL
                SELECT id, external_key, sources FROM directory.account WHERE p_kind = 'account'
            ) x(id, key, sources)
            WHERE v_who.source = ANY(x.sources) AND (p_after IS NULL OR x.id > p_after)
            ORDER BY x.id LIMIT p_limit) e));
END
$$;

-- The records among `p_ids` that a creation source made and the CRM has not taken, with the source.
-- A plugin with a login of its own gets the name of its own sources only: that of another one tells
-- what the contact did there.
CREATE FUNCTION directory_api_v1.source_made(p_cx jsonb, p_ids uuid[]) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    RETURN directory_api_v1._ok((SELECT COALESCE(jsonb_object_agg(e.id, CASE
            WHEN directory_api_v1._from_server() OR directory_api_v1._own(v_who, e.creation_source)
            THEN e.creation_source ELSE '' END), '{}') FROM (
        SELECT id, creation_source, sources FROM directory.person WHERE id = ANY(p_ids)
        UNION ALL
        SELECT id, creation_source, sources FROM directory.organization WHERE id = ANY(p_ids)) e
        WHERE e.creation_source IS NOT NULL AND NOT ('crm' = ANY(e.sources))));
END
$$;

-- Makes a record that a creation source made an ordinary one.
CREATE FUNCTION directory_api_v1.take_over(p_cx jsonb, p_id uuid) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    PERFORM directory_api_v1._take_over(v_who, p_id);
    RETURN directory_api_v1._done(v_who);
END
$$;

-- The record a creation source made for one of the addresses or domains of a person or
-- organization the plugin is about to create (`ClaimRecord`); it is taken over with the new title.
-- Null when there is none.
CREATE FUNCTION directory_api_v1.claim_source_made(p_cx jsonb, p_claim jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_who directory_api_v1.writer;
    v_project uuid := (p_claim->>'project')::uuid;
    v_values text[] := directory_api_v1._texts(p_claim->'values');
    v_keys text[] := directory_api_v1._texts(p_claim->'match_keys');
    v_title text := directory_api_v1._graph_title(p_claim->>'title');
    v_id uuid;
    v_number bigint;
BEGIN
    v_who := directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    IF p_claim->>'kind' = 'person' THEN
        SELECT t.id, t.number INTO v_id, v_number FROM directory.identifier i
        JOIN directory.person t ON t.id = i.entity_id
        WHERE i.project_id = v_project AND i.kind = 'email' AND i.valid_to IS NULL
          AND (i.value_norm = ANY(v_values) OR i.match_key = ANY(v_keys)) AND t.status = 'active'
          AND t.creation_source IS NOT NULL AND NOT ('crm' = ANY(t.sources))
        ORDER BY i.value_norm = ANY(v_values) DESC, t.number LIMIT 1 FOR NO KEY UPDATE OF t;
    ELSE
        SELECT t.id, t.number INTO v_id, v_number FROM directory.identifier i
        JOIN directory.organization t ON t.id = i.entity_id
        WHERE i.project_id = v_project AND i.kind = 'domain' AND i.valid_to IS NULL
          AND (i.value_norm = ANY(v_values) OR i.match_key = ANY(v_keys)) AND t.status = 'active'
          AND t.creation_source IS NOT NULL AND NOT ('crm' = ANY(t.sources))
        ORDER BY i.value_norm = ANY(v_values) DESC, t.number LIMIT 1 FOR NO KEY UPDATE OF t;
    END IF;
    IF v_id IS NULL THEN
        RETURN directory_api_v1._ok(NULL);
    END IF;
    IF v_title IS NULL THEN
        RETURN directory_api_v1._error('invalid', 'the graph refused the entity');
    END IF;
    PERFORM directory_api_v1._take_over(v_who, v_id);
    PERFORM directory_api_v1._crm_delete_unadopted(ARRAY[v_id]);
    PERFORM directory_api_v1._graph_set(v_who, v_id, jsonb_build_object('title', v_title));
    RETURN directory_api_v1._done(v_who, jsonb_build_object('id', v_id, 'number', v_number));
END
$$;

-- The copy of the CRM's records is complete.
CREATE FUNCTION directory_api_v1.mark_backfill_complete(p_cx jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    PERFORM directory_api_v1._seed_sync_state();
    UPDATE directory.sync_state SET backfill_completed_at = now();
    RETURN directory_api_v1._ok(NULL);
END
$$;

-- Whether the copy of the CRM's records has to run: it never completed, or a full check after it
-- found differences.
CREATE FUNCTION directory_api_v1.backfill_needed(p_cx jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM directory_api_v1._begin(p_cx);
    RETURN directory_api_v1._ok(to_jsonb(COALESCE((SELECT backfill_completed_at IS NULL
        OR (last_drift_full_at > backfill_completed_at AND COALESCE(last_drift_count, 0) > 0)
        FROM directory.sync_state), true)));
END
$$;

-- `DomainRule`.
CREATE FUNCTION directory_api_v1.upsert_domain_rule(p_cx jsonb, p_rule jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    PERFORM directory_api_v1._upsert_domain_rule(p_rule);
    RETURN directory_api_v1._ok(NULL);
END
$$;

CREATE FUNCTION directory_api_v1.delete_domain_rule(p_cx jsonb, p_pattern text) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM directory_api_v1._begin(p_cx);
    DELETE FROM directory.domain_rule WHERE pattern = p_pattern;
    RETURN directory_api_v1._ok(NULL);
END
$$;

-- `MatchOverride`.
CREATE FUNCTION directory_api_v1.upsert_match_override(p_cx jsonb, p_override jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    PERFORM directory_api_v1._upsert_match_override(p_override);
    RETURN directory_api_v1._ok(NULL);
END
$$;

CREATE FUNCTION directory_api_v1.delete_match_override(p_cx jsonb, p_id uuid) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM directory_api_v1._begin(p_cx);
    DELETE FROM directory.match_override WHERE id = p_id;
    RETURN directory_api_v1._ok(NULL);
END
$$;

-- Makes the rules exactly the CRM's (`RuleSet`) and records the copy.
CREATE FUNCTION directory_api_v1.copy_rules(p_cx jsonb, p_rules jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM directory_api_v1._begin(p_cx);
    IF directory_api_v1._fenced() THEN
        RETURN directory_api_v1._error('fenced');
    END IF;
    DELETE FROM directory.domain_rule d WHERE NOT EXISTS (
        SELECT 1 FROM jsonb_array_elements(p_rules->'domain_rules') r WHERE r->>'pattern' = d.pattern);
    PERFORM directory_api_v1._upsert_domain_rule(r)
        FROM jsonb_array_elements(p_rules->'domain_rules') r;
    DELETE FROM directory.match_override d WHERE NOT EXISTS (
        SELECT 1 FROM jsonb_array_elements(p_rules->'overrides') r WHERE (r->>'id')::uuid = d.id);
    PERFORM directory_api_v1._upsert_match_override(r)
        FROM jsonb_array_elements(p_rules->'overrides') r;
    PERFORM directory_api_v1._seed_sync_state();
    UPDATE directory.sync_state SET rules_copied_at = now();
    RETURN directory_api_v1._ok(NULL);
END
$$;

-- Whether the copy of the CRM's rules has to run.
CREATE FUNCTION directory_api_v1.rules_copy_needed(p_cx jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM directory_api_v1._begin(p_cx);
    RETURN directory_api_v1._ok(to_jsonb(COALESCE((SELECT rules_copied_at IS NULL
        OR (last_drift_full_at > rules_copied_at AND COALESCE(last_drift_count, 0) > 0)
        FROM directory.sync_state), true)));
END
$$;
