-- instance_preset_local_validate: validates the preset check of the previous migration in its own
-- transaction.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.instance VALIDATE CONSTRAINT instance_preset_check;
