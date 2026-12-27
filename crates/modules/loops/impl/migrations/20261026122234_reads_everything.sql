SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Loops read everything their owner can read (LOOP-FR-02, 05, 06, 26; ADR-0056).
-- Data only, forward only; development data. A version no longer declares
-- `reads.modules` or `reads.data_classes`: a run holds the owner's permission and data classes.
--
-- 1. strip the legacy members from the stored reads;
-- 2. recompute the frozen tool list with the rule of `definition::allowed_tools`, as one SQL
--    expression (a Rust test compares the result with the Rust function on seeded legacy
--    versions; the arch lint admits no functions in migrations);
-- 3. a loop no longer carries a data class.

UPDATE loops.loop_version v
SET allowed_tools = ARRAY(
        SELECT t
        FROM (
            SELECT 'toolset:core' AS t
            UNION
            SELECT 'toolset:' || m
            FROM unnest(ARRAY['tasks', 'notes', 'meetings', 'threads', 'web', 'product', 'ab',
                              'revenue', 'crm']) AS m
            UNION
            SELECT 'tool:' || w FROM unnest(v.writes) AS w
            UNION
            SELECT 'tool:internet.search'
            WHERE coalesce((v.reads #>> '{internet,search}')::boolean, false)
            UNION
            SELECT 'tool:internet.fetch'
            WHERE coalesce((v.reads #>> '{internet,fetch}')::boolean, false)
            UNION
            SELECT 'tool:loops.report_run'
        ) AS every
        ORDER BY t COLLATE "C"
    ),
    reads = v.reads - 'modules' - 'data_classes';

UPDATE loops.loop SET data_class = NULL WHERE data_class IS NOT NULL;
