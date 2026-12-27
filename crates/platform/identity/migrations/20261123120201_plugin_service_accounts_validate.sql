-- plugin_service_accounts_validate: validates the scope check added NOT VALID by the previous
-- migration, in its own transaction so the long lock is not held with the change.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.service_account VALIDATE CONSTRAINT service_account_scopes_or_plugin_check;
