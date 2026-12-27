-- origin_directory: a legacy CRM row the Directory writes for a record the CRM has not adopted has
-- `origin = 'directory'` (release R2, ADR-0126 section 15; the previous release reads such rows as
-- unadopted). Widens the `origin` checks of `crm.person` and `crm.company`; the names are the ones
-- the checks had. The new checks are added NOT VALID here and validated by the next migration in
-- its own transaction, so the scan takes only the light lock.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The old check is replaced by a strictly wider one in the same migration (every old value stays
-- allowed), so no existing client loses a guarantee it relied on.
-- squawk-ignore ban-drop-constraint
ALTER TABLE crm.person DROP CONSTRAINT IF EXISTS person_origin_check;
ALTER TABLE crm.person ADD CONSTRAINT person_origin_check CHECK (origin IN
    ('manual', 'meeting', 'loop', 'import', 'product', 'stripe', 'web_form', 'directory')) NOT VALID;

-- The same strictly wider replacement for companies.
-- squawk-ignore ban-drop-constraint
ALTER TABLE crm.company DROP CONSTRAINT IF EXISTS company_origin_check;
ALTER TABLE crm.company ADD CONSTRAINT company_origin_check CHECK (origin IN
    ('manual', 'meeting', 'loop', 'import', 'product', 'stripe', 'web_form', 'directory')) NOT VALID;
