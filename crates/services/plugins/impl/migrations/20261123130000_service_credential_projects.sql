-- service_credential_projects: the projects a plugin token was approved for (PL8 amendment A1), so
-- a narrowing upgrade can re-narrow the token without asking identity what it holds. Expand
-- only, own schema only; the column has a default, so statements of the previous release keep
-- working. `signing_secret_ref` holds the sealed signing secret (an opaque vault envelope, never
-- the secret).
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE plugins.service_credential
    ADD COLUMN project_ids uuid[] NOT NULL DEFAULT '{}';
