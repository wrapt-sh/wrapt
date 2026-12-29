-- directory_reverse_write_companies: TEMPORARY (ADR-0126 section 15, revoked with the other grants
-- of the reverse dual-write). A creation source can make an organization in the Directory: it is
-- written to `directory.*` and, in the same transaction, to the legacy base rows below, unadopted
-- (`origin = 'directory'`), so the CRM's rows hold every company and every domain the Directory
-- knows. The CRM owns these tables, so the CRM grants. The Directory inserts the rows and deletes
-- them only while they are unadopted; it never updates one.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT INSERT, DELETE ON crm.company TO harness_directory;
GRANT SELECT, INSERT, DELETE ON crm.company_domain TO harness_directory;
