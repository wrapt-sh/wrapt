-- data_class_format_check: a grant's data_class may be a plugin class (ADR-0115).
-- Expand step: the closed list of five literals gains a second arm, the plugin format
-- `<plugin>:<class>`; the five legacy values stay the only unprefixed ones, so `payroll` is still refused. The new
-- constraint is NOT VALID and validated by the next migration; the previous binary (N-1) only reads
-- the five legacy values until a plugin class is installed (PL1b), so it keeps working.
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The old check is replaced by a strictly wider one in the same release, so no existing client loses a guarantee it relied on.
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity."grant" DROP CONSTRAINT grant_data_class_check;
ALTER TABLE identity."grant"
    ADD CONSTRAINT grant_data_class_format_check
    CHECK (data_class IN ('revenue', 'crm.pii', 'recordings.private', 'analytics.pii', 'secrets')
        OR data_class ~ '^[a-z0-9-]+:[a-z0-9._-]+$') NOT VALID;
