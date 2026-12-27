-- r2_shape.sql: a migrated database in the shape release R2 (DR5b, ADR-0126 section 15) leaves
-- behind, so tests can prove that release R1 (this one) still runs when an operator rolls back
-- from R2 to R1. FROZEN: never regenerated. DR5b's `r2_shape_matches_r1_simulation` proves that
-- the real R2 migrations produce this shape; if R2 turns out to differ, that test fails and this
-- file is changed on purpose, with the ADR's "As built: DR5a" block.
--
-- Two parts, split by the marker line that opens part 2 (the helper in
-- `tests/support/r2_shape.rs` applies the flip alone or both):
--   1. the flip (idempotent): the Directory owns prefixes `P` and `C`, and the CRM's `origin`
--      checks accept `'directory'`. Nothing else changes: grants and sequences stay as they are
--      (R2 may only add, never revoke, while R1 is its rollback floor).
--   2. records R2 wrote: one adopted and one unadopted person and organization, with their
--      Directory rows and the reverse-written legacy CRM rows. A legacy row whose `origin` is
--      `'directory'` is a record the CRM has not adopted; adoption gives it a regular origin.
--      Fictional data only (`.example`); `P`/`C` numbers come from the prefixes' own sequences,
--      so R1 creations after this file never collide.

-- The flip -------------------------------------------------------------------------------------
UPDATE graph.prefix SET module = 'directory' WHERE prefix IN ('P', 'C');
UPDATE graph.entity SET module = 'directory' WHERE prefix IN ('P', 'C');

DO $$
DECLARE
    c record;
BEGIN
    FOR c IN
        SELECT conrelid::regclass AS rel, conname FROM pg_constraint
        WHERE conrelid IN ('crm.person'::regclass, 'crm.company'::regclass)
          AND contype = 'c' AND pg_get_constraintdef(oid) LIKE '%origin%'
    LOOP
        EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I', c.rel, c.conname);
    END LOOP;
    ALTER TABLE crm.person ADD CONSTRAINT person_origin_check CHECK (origin IN
        ('manual', 'meeting', 'loop', 'import', 'product', 'stripe', 'web_form', 'directory'));
    ALTER TABLE crm.company ADD CONSTRAINT company_origin_check CHECK (origin IN
        ('manual', 'meeting', 'loop', 'import', 'product', 'stripe', 'web_form', 'directory'));
END $$;

-- @@ r2-records
-- Records R2 wrote ------------------------------------------------------------------------------
-- Adopted: ids 0193a000-...-00a1 (person Ada Adopted, P) and ...-00a2 (company Adopted Works, C).
-- Unadopted: ...-00b1 (person Una Unadopted) and ...-00b2 (company Unadopted Labs).
-- The writer is the platform's own system user, as a plugin's job would be.
DO $$
DECLARE
    project constant uuid := '01930000-0000-7000-8000-00000000de01';
    sys constant uuid := '00000000-0000-7000-8000-000000000001';
    via constant jsonb := jsonb_build_object('type', 'system', 'user_id', sys, 'component', 'directory');
    ap constant uuid := '0193a000-0000-7000-8000-0000000000a1';
    ac constant uuid := '0193a000-0000-7000-8000-0000000000a2';
    up constant uuid := '0193a000-0000-7000-8000-0000000000b1';
    uc constant uuid := '0193a000-0000-7000-8000-0000000000b2';
    n_ap bigint := nextval('graph.key_seq_p');
    n_ac bigint := nextval('graph.key_seq_c');
    n_up bigint := nextval('graph.key_seq_p');
    n_uc bigint := nextval('graph.key_seq_c');
BEGIN
    -- The graph entities: module `directory`, as the real R2 creates them.
    INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, project_id)
    VALUES
        (ap, 'P', n_ap, 'directory', 'person', 'Ada Adopted', 'active', 'org', project),
        (ac, 'C', n_ac, 'directory', 'company', 'Adopted Works', 'active', 'org', project),
        (up, 'P', n_up, 'directory', 'person', 'Una Unadopted', 'active', 'org', project),
        (uc, 'C', n_uc, 'directory', 'company', 'Unadopted Labs', 'active', 'org', project);

    -- The Directory's rows. Adopted records are asserted by the CRM and by the web intake;
    -- unadopted ones by the web intake alone (the CRM has not seen them).
    INSERT INTO directory.person (id, number, project_id, created_by, updated_by, created_via, updated_via, display_name, sources)
    VALUES
        (ap, n_ap, project, sys, sys, via, via, 'Ada Adopted', '{crm,web}'),
        (up, n_up, project, sys, sys, via, via, 'Una Unadopted', '{web}');
    INSERT INTO directory.organization (id, number, project_id, created_by, updated_by, created_via, updated_via, name, website, sources)
    VALUES
        (ac, n_ac, project, sys, sys, via, via, 'Adopted Works', 'https://adopted.example', '{crm,web}'),
        (uc, n_uc, project, sys, sys, via, via, 'Unadopted Labs', 'https://unadopted.example', '{web}');

    INSERT INTO directory.identifier (id, project_id, kind, value_norm, match_key, entity_id, is_primary)
    VALUES
        ('0193a000-0000-7000-8000-0000000001a1', project, 'email', 'ada@adopted.example', 'ada@adopted.example', ap, true),
        ('0193a000-0000-7000-8000-0000000001a2', project, 'domain', 'adopted.example', NULL, ac, true),
        ('0193a000-0000-7000-8000-0000000001b1', project, 'email', 'una@unadopted.example', 'una@unadopted.example', up, true),
        ('0193a000-0000-7000-8000-0000000001b2', project, 'domain', 'unadopted.example', NULL, uc, true);
    INSERT INTO directory.identifier_assertion (id, identifier_id, project_id, source_plugin, method)
    VALUES
        ('0193a000-0000-7000-8000-0000000002a1', '0193a000-0000-7000-8000-0000000001a1', project, 'crm', 'manual'),
        ('0193a000-0000-7000-8000-0000000002a2', '0193a000-0000-7000-8000-0000000001a1', project, 'web', 'intake'),
        ('0193a000-0000-7000-8000-0000000002a3', '0193a000-0000-7000-8000-0000000001a2', project, 'crm', 'manual'),
        ('0193a000-0000-7000-8000-0000000002a4', '0193a000-0000-7000-8000-0000000001a2', project, 'web', 'intake'),
        ('0193a000-0000-7000-8000-0000000002b1', '0193a000-0000-7000-8000-0000000001b1', project, 'web', 'intake'),
        ('0193a000-0000-7000-8000-0000000002b2', '0193a000-0000-7000-8000-0000000001b2', project, 'web', 'intake');
    INSERT INTO directory.relation (id, project_id, kind, from_id, to_id)
    VALUES
        ('0193a000-0000-7000-8000-0000000003a1', project, 'works_at', ap, ac),
        ('0193a000-0000-7000-8000-0000000003b1', project, 'works_at', up, uc);
    INSERT INTO directory.relation_assertion (id, relation_id, project_id, source_plugin, method)
    VALUES
        ('0193a000-0000-7000-8000-0000000004a1', '0193a000-0000-7000-8000-0000000003a1', project, 'crm', 'manual'),
        ('0193a000-0000-7000-8000-0000000004a2', '0193a000-0000-7000-8000-0000000003a1', project, 'web', 'intake'),
        ('0193a000-0000-7000-8000-0000000004b1', '0193a000-0000-7000-8000-0000000003b1', project, 'web', 'intake');

    -- The legacy CRM rows R2 reverse-wrote: a regular origin for the adopted records,
    -- `directory` for the unadopted ones.
    INSERT INTO crm.company (id, number, project_id, created_by, updated_by, created_via, updated_via, name, website, origin)
    VALUES
        (ac, n_ac, project, sys, sys, via, via, 'Adopted Works', 'https://adopted.example', 'web_form'),
        (uc, n_uc, project, sys, sys, via, via, 'Unadopted Labs', 'https://unadopted.example', 'directory');
    INSERT INTO crm.company_domain (domain, company_id, is_primary, source, project_id)
    VALUES
        ('adopted.example', ac, true, 'web_form', project),
        ('unadopted.example', uc, true, 'directory', project);
    INSERT INTO crm.person (id, number, project_id, created_by, updated_by, created_via, updated_via, full_name, origin)
    VALUES
        (ap, n_ap, project, sys, sys, via, via, 'Ada Adopted', 'web_form'),
        (up, n_up, project, sys, sys, via, via, 'Una Unadopted', 'directory');
    INSERT INTO crm.person_email (email, match_key, person_id, is_primary, source, project_id)
    VALUES
        ('ada@adopted.example', 'ada@adopted.example', ap, true, 'web_form', project),
        ('una@unadopted.example', 'una@unadopted.example', up, true, 'directory', project);
    INSERT INTO crm.affiliation (person_id, company_id, title, is_current, source)
    VALUES
        (ap, ac, NULL, true, 'web_form'),
        (up, uc, NULL, true, 'directory');
END $$;
