-- media_purpose_validate: validates the replacement CHECK of the previous migration in its own
-- transaction (squawk: constraint-missing-not-valid).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE files.object VALIDATE CONSTRAINT object_purpose_check;
