-- directory_reverse_write_grants: TEMPORARY (ADR-0126 section 15, revoked in DR7b). Release R2 makes
-- the Directory the writer of people and organizations. A person another plugin creates is written
-- to `directory.*` and, in the same transaction, to the legacy CRM base rows below, so the previous
-- release (R1, the rollback floor) still reads it. The CRM owns these tables, so the CRM grants.
-- Only what the reverse writer uses: it reads the origin of a person and the company an
-- affiliation names, inserts the base rows (person, person_email, affiliation) and deletes them
-- (only the unadopted ones, `origin = 'directory'`, when a plugin purge leaves the person with no
-- source); it never updates or writes a CRM facet (deal, owner, next action, timeline). Companies are not written in R2 (the Directory creates none).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SCHEMA crm TO harness_directory;
GRANT SELECT ON crm.company TO harness_directory;
GRANT SELECT, INSERT, DELETE ON crm.person TO harness_directory;
GRANT SELECT, INSERT, DELETE ON crm.person_email TO harness_directory;
GRANT SELECT, INSERT, DELETE ON crm.affiliation TO harness_directory;
