-- task_contract_type_key_project_fk: contract step of ADR-0112 (PJ8c types fk, release 3 of 3). A task points at its type within its own project: (platform_project_id, type_key) references task_type (project_id, key), so a task cannot use another project's type. NOT VALID: the next file checks the rows that exist.
-- First a tail seed, so that a database where some project was never seeded still migrates (see the statement). platform_project_id and type_key are both NOT NULL, so no row escapes the check by a NULL.
-- squawk-ignore-file prefer-robust-stmts
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- Tail seed (the same statements are in the file that adds the key and in the validate file). Normally it
-- adds nothing: the backfill job has seeded every project that holds tasks. New ids are UUIDv7 built in SQL
-- (48-bit millisecond time, version 7 bits set on a random uuid), as ADR-0003 asks.
-- (a) A project that holds tasks and has no type at all gets the first project's whole default catalog:
-- every type, every task field definition and every mapping, the same set seed_project gives a new project.
WITH empty AS (
    SELECT DISTINCT t.platform_project_id AS project_id FROM tasks.task t
    WHERE t.platform_project_id <> '01930000-0000-7000-8000-00000000de01'
      AND NOT EXISTS (SELECT 1 FROM tasks.task_type x WHERE x.project_id = t.platform_project_id)
), types AS (
    INSERT INTO tasks.task_type (key, label, color, icon, template_md, position, project_id)
    SELECT f.key, f.label, f.color, f.icon, f.template_md, f.position, e.project_id
    FROM empty e CROSS JOIN tasks.task_type f WHERE f.project_id = '01930000-0000-7000-8000-00000000de01'
    ON CONFLICT (project_id, key) DO NOTHING
), defs AS (
    INSERT INTO tasks.custom_field_def (id, entity_type, key, label, type, options, required, position, project_id)
    SELECT encode(set_bit(set_bit(overlay(uuid_send(gen_random_uuid()) placing substring(int8send(floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint) FROM 3) FROM 1 FOR 6), 52, 1), 53, 1), 'hex')::uuid, 'task', d.key, d.label, d.type, d.options, d.required, d.position, e.project_id
    FROM empty e CROSS JOIN tasks.custom_field_def d WHERE d.project_id = '01930000-0000-7000-8000-00000000de01' AND d.entity_type = 'task'
    ON CONFLICT (project_id, entity_type, key) DO NOTHING
)
INSERT INTO tasks.type_field (type_key, field_key, position, rule, project_id)
SELECT tf.type_key, tf.field_key, tf.position, tf.rule, e.project_id
FROM empty e CROSS JOIN tasks.type_field tf WHERE tf.project_id = '01930000-0000-7000-8000-00000000de01'
ON CONFLICT (project_id, type_key, field_key) DO NOTHING;

-- (b) A project that has types but lacks the key of one of its tasks gets that one type from the first
-- project, with its fields and their definitions (it was customised, so nothing else is added).
WITH added AS (
    INSERT INTO tasks.task_type (key, label, color, icon, template_md, position, project_id)
    SELECT f.key, f.label, f.color, f.icon, f.template_md, f.position, m.project_id
    FROM (SELECT DISTINCT platform_project_id AS project_id, type_key FROM tasks.task) m
    JOIN tasks.task_type f ON f.project_id = '01930000-0000-7000-8000-00000000de01' AND f.key = m.type_key
    WHERE NOT EXISTS (SELECT 1 FROM tasks.task_type x WHERE x.project_id = m.project_id AND x.key = m.type_key)
    ON CONFLICT (project_id, key) DO NOTHING
    RETURNING project_id, key
), defs AS (
    INSERT INTO tasks.custom_field_def (id, entity_type, key, label, type, options, required, position, project_id)
    SELECT encode(set_bit(set_bit(overlay(uuid_send(gen_random_uuid()) placing substring(int8send(floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint) FROM 3) FROM 1 FOR 6), 52, 1), 53, 1), 'hex')::uuid, 'task', d.key, d.label, d.type, d.options, d.required, d.position, x.project_id
    FROM (SELECT DISTINCT a.project_id, tf.field_key
          FROM added a JOIN tasks.type_field tf ON tf.project_id = '01930000-0000-7000-8000-00000000de01' AND tf.type_key = a.key) x
    JOIN tasks.custom_field_def d ON d.project_id = '01930000-0000-7000-8000-00000000de01' AND d.entity_type = 'task' AND d.key = x.field_key
    ON CONFLICT (project_id, entity_type, key) DO NOTHING
)
INSERT INTO tasks.type_field (type_key, field_key, position, rule, project_id)
SELECT a.key, tf.field_key, tf.position, tf.rule, a.project_id
FROM added a JOIN tasks.type_field tf ON tf.project_id = '01930000-0000-7000-8000-00000000de01' AND tf.type_key = a.key
ON CONFLICT (project_id, type_key, field_key) DO NOTHING;

ALTER TABLE tasks.task ADD CONSTRAINT task_type_key_project_fk FOREIGN KEY (platform_project_id, type_key) REFERENCES tasks.task_type (project_id, key) NOT VALID;
