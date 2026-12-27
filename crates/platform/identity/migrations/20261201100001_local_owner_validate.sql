-- local_owner_validate: validates the foreign key and the widened checks of the previous migration
-- in their own transaction.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.instance VALIDATE CONSTRAINT instance_local_owner_id_fkey;
ALTER TABLE identity.session VALIDATE CONSTRAINT session_sign_in_method_check;
ALTER TABLE identity.desktop_login VALIDATE CONSTRAINT desktop_login_sign_in_method_check;
