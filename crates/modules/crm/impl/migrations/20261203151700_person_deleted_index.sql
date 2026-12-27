-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- person_deleted: the trash purge of people (retention plan D3, ADR-0019) reads the people whose
-- deleted_at is past the horizon, like the deal and company purges do with deal_deleted and
-- company_deleted. Built concurrently; the table is read and written while it builds.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY person_deleted ON crm.person (deleted_at) WHERE deleted_at IS NOT NULL;
