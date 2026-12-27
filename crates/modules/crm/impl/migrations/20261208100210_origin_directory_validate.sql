-- origin_directory_validate: validates the widened `origin` checks of the previous migration in
-- their own transaction (release R2, ADR-0126 section 15).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE crm.person VALIDATE CONSTRAINT person_origin_check;
ALTER TABLE crm.company VALIDATE CONSTRAINT company_origin_check;
