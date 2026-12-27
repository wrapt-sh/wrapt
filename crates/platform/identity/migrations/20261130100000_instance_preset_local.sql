-- instance_preset_local: the `local` preset and the preset's "applied" marker (OV1, ADR-0123).
-- Expand only (ADR-0003): the inline CHECK of `preset` (named `instance_preset_check` by Postgres)
-- is replaced by a wider one added NOT VALID (validated by the next migration), and one nullable
-- column is added. The previous binary reads an unknown preset as none (`InstancePreset::parse`)
-- and does not know the column. Qualify every object with the crate's schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Widening: the constraint is re-added immediately as NOT VALID and validated in the next file.
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.instance DROP CONSTRAINT instance_preset_check;
ALTER TABLE identity.instance
    ADD CONSTRAINT instance_preset_check CHECK (preset IN ('personal', 'company', 'local')) NOT VALID;

-- When the shell applied the chosen preset's defaults (plugins, sign-up mode). NULL until then.
ALTER TABLE identity.instance ADD COLUMN preset_applied_at timestamptz;

-- An instance that already has a preset was set up by hand: mark it applied so the wizard does
-- not re-apply the defaults over its plugin choices.
UPDATE identity.instance SET preset_applied_at = now() WHERE preset IS NOT NULL AND preset_applied_at IS NULL;
