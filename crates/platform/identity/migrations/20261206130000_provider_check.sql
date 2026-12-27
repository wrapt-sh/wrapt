-- provider_check: the provider check after a move (OV4g, ADR-0125). Expand only (ADR-0003): two
-- nullable columns on the login state, which nothing existing reads or sets, and one new table.
-- `purpose` null means an ordinary sign-in; `provider_check` marks an admin's check of a provider
-- at this instance's own callback, which signs nobody in. `started_by` is the admin who started it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.oidc_login ADD COLUMN purpose text;
ALTER TABLE identity.oidc_login ADD COLUMN started_by uuid;

-- The latest outcome of a check per provider and origin: the answer is one row, never a history.
CREATE TABLE identity.provider_check (
    provider_id uuid NOT NULL REFERENCES identity.auth_provider (id) ON DELETE CASCADE,
    origin text NOT NULL,
    status text NOT NULL CHECK (status IN ('passed', 'failed')),
    reason text,
    checked_at timestamptz NOT NULL,
    checked_by uuid REFERENCES identity."user" (id) ON DELETE SET NULL,
    PRIMARY KEY (provider_id, origin)
);
