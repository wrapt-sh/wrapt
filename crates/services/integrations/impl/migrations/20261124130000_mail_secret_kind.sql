-- mail_secret_kind: a new credential kind for the SMTP password of the instance mail settings
-- (OS6j, ADR-0120). Widens the CHECK on integrations.credential.kind: the check is re-added NOT
-- VALID, then validated (every existing row satisfies the wider set).
-- Qualify every object with the crate's schema (integrations.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE integrations.credential DROP CONSTRAINT credential_kind_check;
ALTER TABLE integrations.credential
    ADD CONSTRAINT credential_kind_check CHECK (kind IN ('oauth', 'oauth_refresh', 'api_key', 'app_installation', 'webhook_secret', 'pool_credential', 'runner_secret', 'mail_secret')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE integrations.credential VALIDATE CONSTRAINT credential_kind_check;
