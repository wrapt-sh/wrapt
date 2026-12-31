-- The interface through which a plugin reaches Wrapt's shared tables (ADR-0136).
--
-- Every function does what the function of the same name in `wrapt_foundation_v1` does, for the
-- plugin that is logged in: its comment there says what it takes and gives. The views `my_*` show
-- a plugin its own rows. The server's own code uses the same functions; it is not limited here,
-- because it checks before what each of its modules may do.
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

CREATE FUNCTION wrapt_api_v1.guard_shared(p_module text, p_record uuid) RETURNS boolean
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.guard_shared(NULL, $1, $2) $$;

CREATE FUNCTION wrapt_api_v1.guard_exclusive(p_module text, p_record uuid) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.guard_exclusive(NULL, $1, $2) $$;

CREATE FUNCTION wrapt_api_v1.fence_set(p_module text) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.fence_set(NULL, $1) $$;

CREATE FUNCTION wrapt_api_v1.fence_clear(p_module text, p_before timestamptz) RETURNS boolean
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.fence_clear(NULL, $1, $2) $$;

-- ---- Events, audit, records and links ------------------------------------------------------

CREATE FUNCTION wrapt_api_v1.event_publish(p_events jsonb) RETURNS uuid[]
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.event_publish(NULL, $1) $$;

CREATE FUNCTION wrapt_api_v1.event_drop_unpublished(p_module text) RETURNS bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.event_drop_unpublished(NULL, $1) $$;

CREATE FUNCTION wrapt_api_v1.audit_append(p_entry jsonb) RETURNS uuid
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.audit_append(NULL, $1) $$;

CREATE FUNCTION wrapt_api_v1.source_find(p_refs text[]) RETURNS TABLE (reference text, id uuid, via_alias boolean, survivor uuid)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT * FROM wrapt_foundation_v1.source_find($1) $$;

CREATE FUNCTION wrapt_api_v1.source_resolve(p_ids uuid[], p_lock text) RETURNS TABLE (id uuid, prefix text, number bigint, external_key text, parent_id uuid, child_kind text, child_number bigint, parent_number bigint, module text, entity_type text, state text, merged_into uuid, visibility text, acl_principals uuid[], data_class text, data_classes text[], project_id uuid, shared_project_ids uuid[], openers text[])
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT * FROM wrapt_foundation_v1.source_resolve(NULL, $1, $2) $$;

CREATE FUNCTION wrapt_api_v1.key_next(p_prefix text) RETURNS bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.key_next(NULL, $1) $$;

CREATE FUNCTION wrapt_api_v1.entity_add(p_entity jsonb) RETURNS bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.entity_add(NULL, $1) $$;

CREATE FUNCTION wrapt_api_v1.entity_set(p_ids uuid[], p_patch jsonb, p_origin jsonb) RETURNS uuid[]
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.entity_set(NULL, $1, $2, $3) $$;

CREATE FUNCTION wrapt_api_v1.entity_project_set(p_ids uuid[], p_project uuid) RETURNS bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.entity_project_set(NULL, $1, $2) $$;

CREATE FUNCTION wrapt_api_v1.entity_share_set(p_id uuid, p_projects uuid[], p_origin jsonb) RETURNS boolean
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.entity_share_set(NULL, $1, $2, $3) $$;

CREATE FUNCTION wrapt_api_v1.entity_openers_set(p_id uuid, p_openers text[], p_origin jsonb) RETURNS text
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.entity_openers_set(NULL, $1, $2, $3) $$;

CREATE FUNCTION wrapt_api_v1.entity_hold(p_ids uuid[], p_targets uuid[]) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.entity_hold(NULL, $1, $2) $$;

CREATE FUNCTION wrapt_api_v1.entity_state(p_ids uuid[], p_state text, p_origin jsonb) RETURNS TABLE (link_id uuid, from_id uuid, to_id uuid, kind text, source text)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT * FROM wrapt_foundation_v1.entity_state(NULL, $1, $2, $3) $$;

CREATE FUNCTION wrapt_api_v1.alias_add(p_alias text, p_id uuid) RETURNS boolean
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.alias_add(NULL, $1, $2) $$;

CREATE FUNCTION wrapt_api_v1.link_add(p_link jsonb, p_origin jsonb) RETURNS uuid
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.link_add(NULL, $1, $2) $$;

CREATE FUNCTION wrapt_api_v1.link_remove(p_id uuid, p_origin jsonb) RETURNS TABLE (link_id uuid, from_id uuid, to_id uuid, kind text, source text)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT * FROM wrapt_foundation_v1.link_remove(NULL, $1, $2) $$;

CREATE FUNCTION wrapt_api_v1.link_remove_between(p_from uuid, p_to uuid, p_kind text, p_source text, p_anchor_key text, p_origin jsonb) RETURNS uuid
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.link_remove_between(NULL, $1, $2, $3, $4, $5, $6) $$;

CREATE FUNCTION wrapt_api_v1.link_fk_set(p_from uuid, p_to uuid, p_kind text, p_field text, p_origin jsonb) RETURNS TABLE (op text, link_id uuid, to_id uuid)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT * FROM wrapt_foundation_v1.link_fk_set(NULL, $1, $2, $3, $4, $5) $$;

CREATE FUNCTION wrapt_api_v1.mention_set(p_from uuid, p_field text, p_add jsonb, p_remove jsonb, p_origin jsonb) RETURNS TABLE (op text, link_id uuid, to_id uuid)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT * FROM wrapt_foundation_v1.mention_set(NULL, $1, $2, $3, $4, $5) $$;

CREATE FUNCTION wrapt_api_v1.user_mention_set(p_id uuid, p_field text, p_users uuid[], p_origin jsonb) RETURNS TABLE (op text, user_id uuid)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT * FROM wrapt_foundation_v1.user_mention_set(NULL, $1, $2, $3, $4) $$;

CREATE FUNCTION wrapt_api_v1.entity_merge(p_loser uuid, p_winner uuid, p_origin jsonb) RETURNS jsonb
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.entity_merge(NULL, $1, $2, $3) $$;

CREATE FUNCTION wrapt_api_v1.entity_unmerge(p_loser uuid, p_winner uuid, p_trail jsonb, p_undo_until timestamptz, p_origin jsonb) RETURNS jsonb
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$ SELECT wrapt_foundation_v1.entity_unmerge(NULL, $1, $2, $3, $4, $5) $$;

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

-- ---- Rights ----------------------------------------------------------------------------------

-- A migration that adds a function repeats these for it; a test finds one that everybody may call.
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA wrapt_foundation_v1, wrapt_api_v1 FROM PUBLIC;
GRANT USAGE ON SCHEMA wrapt_api_v1 TO wrapt_api_user;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA wrapt_api_v1 TO wrapt_api_user;
REVOKE INSERT, UPDATE, DELETE ON wrapt_api_v1.my_entity, wrapt_api_v1.my_link FROM harness_wrapt_api_v1;
GRANT SELECT ON wrapt_api_v1.my_entity, wrapt_api_v1.my_link TO wrapt_api_user;

GRANT USAGE ON SCHEMA wrapt_foundation_v1 TO wrapt_foundation;
GRANT EXECUTE ON FUNCTION
    wrapt_foundation_v1.session_owner, wrapt_foundation_v1.next_id,
    wrapt_foundation_v1.guard_shared, wrapt_foundation_v1.guard_exclusive,
    wrapt_foundation_v1.fence_set, wrapt_foundation_v1.fence_clear,
    wrapt_foundation_v1.event_publish, wrapt_foundation_v1.event_drop_unpublished,
    wrapt_foundation_v1.audit_append, wrapt_foundation_v1.source_find,
    wrapt_foundation_v1.source_resolve, wrapt_foundation_v1.key_next,
    wrapt_foundation_v1.entity_add, wrapt_foundation_v1.entity_set,
    wrapt_foundation_v1.entity_project_set, wrapt_foundation_v1.entity_share_set,
    wrapt_foundation_v1.entity_openers_set, wrapt_foundation_v1.entity_hold,
    wrapt_foundation_v1.entity_state, wrapt_foundation_v1.alias_add,
    wrapt_foundation_v1.link_add, wrapt_foundation_v1.link_remove,
    wrapt_foundation_v1.link_remove_between, wrapt_foundation_v1.link_fk_set,
    wrapt_foundation_v1.mention_set, wrapt_foundation_v1.user_mention_set,
    wrapt_foundation_v1.entity_merge, wrapt_foundation_v1.entity_unmerge
    TO wrapt_foundation;
