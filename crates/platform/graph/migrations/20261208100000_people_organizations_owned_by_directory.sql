-- people_organizations_owned_by_directory: release R2 of the Directory program (ADR-0126 sections
-- 2 and 15, plan DR5b) moves the `P` and `C` prefixes from the CRM to the Directory. Only the owner
-- changes: ids, numbers, aliases, states and titles stay as they are. Idempotent. A previous
-- release (R1) accepts either owner for these two prefixes and keeps working on the result.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

UPDATE graph.prefix SET module = 'directory' WHERE prefix IN ('P', 'C') AND module = 'crm';
UPDATE graph.entity SET module = 'directory' WHERE prefix IN ('P', 'C') AND module = 'crm';
